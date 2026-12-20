import { RunStatusStrip } from "@/components/RunReviewCard"
import { BackgroundConversationsBar, type BackgroundConversationItem } from "@/components/BackgroundConversationsBar"
import { MessageStream } from "@/components/MessageStream"
import { MarkdownCommandsContext } from "@/components/AssistantMarkdown"
import { QueuedComposerBar } from "@/components/QueuedComposerBar"
import type { SubmissionActions } from "@/components/SubmittedInputActions"
import { isActiveInput, type InputPayload, type SubmittedInput } from "@/lib/submissionCoordinator"
import { retryInputFromTranscript } from "@/lib/retryInput"
import { restoreInputToDraft } from "@/lib/inputAttachments"
import { cn } from "@/lib/utils"
import { useInstalledCliCapabilities } from "@/hooks/useInstalledCliCapabilities"
import { useComputerUse } from "@/hooks/useComputerUse"
import { computerUse } from "@/lib/computerUse"
import { ComputerUseControllerStrip, ComputerUsePermissionDialog } from "@/components/ComputerUse"
import { composerFeatureCapabilities } from "@/lib/composerCapabilities"
import { isAuthoredUserMessage } from "@/lib/messageOrigin"
import { parseCommand } from "@/lib/commandRegistry"
import { InputRecovery } from "@/components/InputRecovery"
import type { SubmitOutcome } from "@/lib/submission"
import { useEffect, lazy, useMemo, useRef, useState, useSyncExternalStore, useCallback, Suspense } from "react"
import type { UnlistenFn } from "@tauri-apps/api/event"
import { toast } from "sonner"
import {
  detectClaudeCli, detectEffortLevels,
  previewSessionRewind, rewindSessionFiles, claudeCapabilities, readSessionTranscript,
  deleteSessionJsonl, collabListSwarms, onCollabEvent, createDir, scratchDefaultDir,
  type CollabEvent, type SessionMeta, type SwarmSession
} from "@/lib/ipc"
import type { ReviewRunDiff } from "@/lib/diff"
import { publishLiveRuntimeSummaries, type LiveRuntimeSummary } from "@/lib/runtimeStatus"
import { RuntimeStatus } from "@/components/RuntimeStatus"
import { CheckpointRewindController, checkpointMessageId } from "@/lib/checkpoints"
import { CheckpointRewindDialog } from "@/components/CheckpointRewindDialog"
import { AgentFeaturesPanel } from "@/components/AgentFeaturesPanel"
import { TranscriptHistoryPreview, type TranscriptHistoryRequest } from "@/components/TranscriptHistoryPreview"
import { compactHistoryTarget } from "@/lib/transcriptNavigation"
import { migrateLegacyProxyPassword } from "@/lib/proxy"
import { UpstreamStatusBanner } from "@/components/UpstreamStatusBanner"
import { loadSettings } from "@/lib/settings"
import type { AppSettings } from "@/lib/settings"
import {
  EMPTY_COMPOSER_PREFS, fallbackComposerPrefsForApiProfile, isComposerModelAllowed,
  loadGlobalDefault, type ComposerPrefs
} from "@/lib/composerPrefs"
import { ComposerDraftStore, emptyComposerDraft, type ComposerDraft } from "@/lib/composerDrafts"
import { loadCollabSettings } from "@/lib/collabSettings"
import { getProjectEnv, loadProjectEnvStore } from "@/lib/projectEnv"
import { loadSlashCommandsCache, mergeSlashCommands, slashCommandGeneration, slashCommandsFromSkills } from "@/lib/slashCommands"
import { listSkills, type Skill } from "@/lib/plugins"
import {
  cleanupManagedGlobalClaudeSettings, loadThirdPartyApiConfig, loadThirdPartyApiStore,
  migrateLegacyThirdPartyApiKeys, providerComposerModelOptions
} from "@/lib/thirdPartyApi"
import { isOfficialApi } from "@/lib/oauthUsage"
import { planUsage, seedPlanUsage } from "@/lib/planUsage"
import { liveContextUsage } from "@/lib/contextUsage"
import { reduce, init as reducerInit } from "@/lib/reducer"
import { runningSubagentCount } from "@/lib/subagents"
import { addProject, isScratchProject, listProjects, removeProject as removeProjectStore, type Project } from "@/lib/projects"
import type { DocumentPayload, ImagePayload, UIMessage } from "@/types/ui"
import type { ClaudeEvent } from "@/types/events"
import { Welcome } from "@/components/Welcome"
import { BuddyLoader } from "@/components/BuddyLoader"
import { AppChrome } from "@/components/AppChrome"
import { TooltipProvider } from "@/components/ui/tooltip"
import { Toaster } from "@/components/ui/sonner"
import { getSessionTitle, setSessionTitle } from "@/lib/sessionTitles"
import { sessionDisplayTitle } from "@/lib/sessionDisplayTitle"
import { isArchived, toggleArchive, unarchive } from "@/lib/archivedSessions"
import { unpin } from "@/lib/pinned"
import { subscribeSettingsBus } from "@/lib/settingsBus"
import { sidebarSessionKey } from "@/lib/sidebarActivity"
import { checkForAppUpdate } from "@/lib/updater"
import { isAskUserQuestionRequest } from "@/lib/askUserQuestion"
import { isEditableShortcutTarget } from "@/lib/keyboard"
import type { RetryInput, SendOptions, ConversationOwner, InputContext } from "@/session/types"
import {
  currentAuthorizationRevision, currentApiProfileKey, currentApiLaunchProfileKey,
  submissionTargetLabel, currentComposerDefault, cloneComposerPrefs, sameComposerPrefs
} from "@/session/runtimeSettings"
import { chatTitle, findInitSessionId, latestSessionInit, countDiffFiles, collectFailedRetryableMessageIds } from "@/session/sessionSelectors"
import { useSessionLaunch } from "@/session/useSessionLaunch"
import { createSubmissionAdapter } from "@/session/createSubmissionAdapter"
import { useProjectWorktree } from "@/hooks/useProjectWorktree"
import { useSessionState } from "@/session/useSessionState"
import { useSessionAccess } from "@/session/useSessionAccess"
import { useSessionReview } from "@/session/useSessionReview"
import { useSessionFeedback } from "@/session/useSessionFeedback"
import { useSessionLifecycle } from "@/session/useSessionLifecycle"
import { useSessionPreferences } from "@/session/useSessionPreferences"
import { useSessionNavigation } from "@/session/useSessionNavigation"

const SUGGESTIONS = [
  "帮我想个合适的入门任务，把它实现出来，再一步步给我讲解决方案",
  "给我讲讲这个项目",
  "扫一遍代码，列出潜在的 bug 与改进点"
]

const AddProjectDialog = lazy(() =>
  import("@/components/AddProjectDialog").then((m) => ({
    default: m.AddProjectDialog
  }))
)
const ChatHeader = lazy(() =>
  import("@/components/ChatHeader").then((m) => ({ default: m.ChatHeader }))
)
const Composer = lazy(() =>
  import("@/components/Composer").then((m) => ({ default: m.Composer }))
)
const ConfirmDialog = lazy(() =>
  import("@/components/ConfirmDialog").then((m) => ({
    default: m.ConfirmDialog
  }))
)
const ClaudeWorkspaceTrustDialog = lazy(() =>
  import("@/components/ClaudeWorkspaceTrustDialog").then((m) => ({
    default: m.ClaudeWorkspaceTrustDialog
  }))
)
const PluginsView = lazy(() =>
  import("@/components/PluginsView").then((m) => ({ default: m.PluginsView }))
)
const HistoryView = lazy(() =>
  import("@/components/HistoryView").then((m) => ({ default: m.HistoryView }))
)
const SettingsWorkspace = lazy(() =>
  import("@/components/Settings").then((m) => ({
    default: m.SettingsWorkspace
  }))
)
const DiffOverview = lazy(() =>
  import("@/components/DiffOverview").then((m) => ({
    default: m.DiffOverview
  }))
)
const CollaborationFlow = lazy(() =>
  import("@/components/CollaborationFlow").then((m) => ({
    default: m.CollaborationFlow
  }))
)
const SubagentsPanel = lazy(() =>
  import("@/components/SubagentsPanel").then((m) => ({
    default: m.SubagentsPanel
  }))
)
const PermissionDialog = lazy(() =>
  import("@/components/PermissionDialog").then((m) => ({
    default: m.PermissionDialog
  }))
)
const UserInputDialog = lazy(() =>
  import("@/components/UserInputDialog").then((m) => ({
    default: m.UserInputDialog
  }))
)
const ProjectPicker = lazy(() =>
  import("@/components/ProjectPicker").then((m) => ({
    default: m.ProjectPicker
  }))
)
const ProjectActionsBar = lazy(() =>
  import("@/components/ProjectActionsBar").then((m) => ({
    default: m.ProjectActionsBar
  }))
)
const RenameSessionDialog = lazy(() =>
  import("@/components/RenameSessionDialog").then((m) => ({
    default: m.RenameSessionDialog
  }))
)
const Sidebar = lazy(() =>
  import("@/components/Sidebar").then((m) => ({ default: m.Sidebar }))
)

function PaneLoader({ label = "正在加载界面…" }: { label?: string }) {
  return (
    <div className="flex-1 min-h-0 grid place-items-center">
      <BuddyLoader label={label} />
    </div>
  )
}

function ComposerLoader() {
  return (
    <div className="shrink-0 px-6 pb-6">
      <div className="mx-auto max-w-3xl rounded-[24px] border bg-card p-4 shadow-sm xl:max-w-4xl 2xl:max-w-5xl">
        <div className="h-14 rounded-2xl bg-muted/60" />
      </div>
    </div>
  )
}

function SidebarLoader() {
  return (
    <aside className="w-64 shrink-0 overflow-hidden rounded-lg bg-sidebar p-3">
      <div className="mb-3 h-8 rounded-md bg-sidebar-accent/70" />
      <div className="mb-3 h-8 rounded-md border border-sidebar-border/60" />
      <div className="space-y-2">
        <div className="h-3 w-16 rounded bg-sidebar-accent/70" />
        <div className="h-8 rounded-md bg-sidebar-accent/50" />
        <div className="h-8 rounded-md bg-sidebar-accent/40" />
      </div>
    </aside>
  )
}

type PendingDeleteSession = {
  project: Project
  sessionId: string
  title: string
}
type ReturnView = "chat" | "plugins" | "history"
type ChatReturnTarget =
  | { kind: "project"; project: Project }
  | { kind: "session"; project: Project; session: SessionMeta }

type DiffPanelScope =
  | { kind: "all" }
  | { kind: "review"; review: ReviewRunDiff }

function sameCollabWorkspace(a: string | null | undefined, b: string | null | undefined): boolean {
  if (!a || !b) return false
  const normalize = (p: string) => p.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase()
  return normalize(a) === normalize(b)
}

function reduceCollabBadgeSwarms(
  swarms: readonly SwarmSession[],
  event: CollabEvent,
  projectCwd: string
): SwarmSession[] {
  switch (event.type) {
    case "swarmUpdated": {
      if (!sameCollabWorkspace(event.swarm.cwd, projectCwd)) return [...swarms]
      const idx = swarms.findIndex((s) => s.id === event.swarm.id)
      if (idx >= 0) {
        const copy = [...swarms]
        copy[idx] = event.swarm
        return copy
      }
      return [event.swarm, ...swarms]
    }
    case "workerUpdated":
      return swarms.map((s) => {
        if (s.id !== event.swarmId) return s
        const exists = s.workers.some((w) => w.id === event.worker.id || w.name === event.worker.name)
        const workers = exists
          ? s.workers.map((w) => (w.id === event.worker.id || w.name === event.worker.name ? event.worker : w))
          : [...s.workers, event.worker]
        return { ...s, workers }
      })
    case "permissionRequested":
      return swarms.map((s) => {
        if (s.id !== event.swarmId) return s
        const exists = s.pendingPermissions.some((p) => p.id === event.request.id)
        return exists ? s : { ...s, pendingPermissions: [...s.pendingPermissions, event.request] }
      })
    case "permissionResolved":
      return swarms.map((s) =>
        s.id !== event.swarmId
          ? s
          : { ...s, pendingPermissions: s.pendingPermissions.filter((p) => p.id !== event.requestId) }
      )
    case "swarmDeleted":
      return swarms.filter((s) => s.id !== event.swarmId)
    default:
      return [...swarms]
  }
}

const APP_COMMANDS = ["swarm", "clear", "reset", "permissions"]

export default function App() {
  const session = useSessionState()
  const {
    state, dispatch, sessionId, setSessionId, streaming, setStreaming, project, setProject,
    selectedSessionId, setSelectedSessionId, selectedSessionMeta, setSelectedSessionMeta,
    transcriptNavigation, setTranscriptNavigation, planMode, collaborationMode, setCollaborationMode,
    sessionPermissionMode, composerPrefs, setComposerPrefs, globalDefault, setGlobalDefault,
    effortLevels, setEffortLevels, sessionComposer, setSessionComposer, sidebarRefreshKey,
    setSidebarRefreshKey, loadingSession, runningTick, setRunningTick,
    reviewDiffs, setReviewDiffs, permissionRequests, sentInputVersion, stateRef, sessionIdRef,
    selectedSessionIdRef, activeRuntimeIdRef, runningSessionsRef, sentInputsRef, sessionComposerRef,
    permissionModeSourceRef, collabMcpEnabledRef, installedSkillCommandsRef, switchTokenRef,
    ownersRef, permissionReceiptsRef, checkpointControllerRef, checkpointBranchPreparingRef,
    viewOwnerRef, activeConversationKey, recoveryViewToken, currentUiIntentRef, submissionAdapterRef,
    coordinatorRef, pendingApiRuntimeRefreshRef, pendingComposerRuntimeRefreshRef, pendingForkRef,
    applyPermissionModeState, applyDefaultPermissionModeState
  } = session
  const access = useSessionAccess(session)
  const {
    inputConfirmation, confirmInputAction, settleInputAction, pendingClaudeWorkspaceTrust,
    settleClaudeWorkspaceTrust, trustPendingClaudeWorkspace, settlePermissionRequest
  } = access
  const review = useSessionReview(session)
  const feedback = useSessionFeedback(session)
  const { openSettingsRef, unreadCompletionsRef, syncUnreadBadge, viewedSessionKeyRef } = feedback
  const lifecycle = useSessionLifecycle(session, access, review, feedback)
  const {
    closeRunningSession, detachActiveSession, stopRunningSessionForJsonl,
    stopRunningSessionsForProject, stop
  } = lifecycle
  const preferences = useSessionPreferences(session, lifecycle)
  const {
    refreshActiveApiRuntime, refreshActiveComposerRuntime, writeCurrentPermissionModeSidecar,
    refreshContextSummary, handleModelEffortChange
  } = preferences
  const navigation = useSessionNavigation(session, lifecycle)
  const { switchProject, switchSession, navigateSession, openBackgroundConversation } = navigation

  const services = { session, lifecycle, review, access, preferences, feedback }
  const ensureSession = useSessionLaunch(services)
  submissionAdapterRef.current = createSubmissionAdapter(services, ensureSession)

  const [cliPath, setCliPath] = useState<string | null>(null)
  const [projects, setProjects] = useState<Project[]>([])
  const [showAdd, setShowAdd] = useState(false)
  const [showSettings, setShowSettings] = useState(false)
  const [showPlugins, setShowPlugins] = useState(false)
  const [showHistory, setShowHistory] = useState(false)
  const [historyPreview, setHistoryPreview] = useState<TranscriptHistoryRequest | null>(null)
  useEffect(() => { setTranscriptNavigation(null); setHistoryPreview(null) }, [project?.id, selectedSessionId])
  const [chatReturnTarget, setChatReturnTarget] =
    useState<ChatReturnTarget | null>(null)
  const [sidebarVisible, setSidebarVisible] = useState(true)
  const [settingsSection, setSettingsSection] = useState("general")
  const installedCli = useInstalledCliCapabilities()
  useEffect(() => {
    let generation = 0
    const refreshEffortLevels = () => {
      const request = ++generation
      void detectEffortLevels().then((levels) => {
        if (request === generation) setEffortLevels(levels)
      }).catch(() => {
        if (request === generation) setEffortLevels([])
      })
    }
    refreshEffortLevels()
    window.addEventListener("claudinal:cli-installation-changed", refreshEffortLevels)
    return () => {
      generation++
      window.removeEventListener("claudinal:cli-installation-changed", refreshEffortLevels)
    }
  }, [])
  // 当前会话的"已显式覆盖" composer prefs（来自 sidecar），用于 effortSource 判定
  const [thirdPartyApiVersion, setThirdPartyApiVersion] = useState(0)
  const planUsageSnapshot = useSyncExternalStore(planUsage.subscribe, planUsage.getSnapshot, planUsage.getSnapshot)
  const [draft, setDraft] = useState("")
  const [draftImages, setDraftImages] = useState<ImagePayload[]>([])
  const [draftDocuments, setDraftDocuments] = useState<DocumentPayload[]>([])
  const [externalComposerDraft, setExternalComposerDraft] = useState<{ key: string; draft: ComposerDraft } | null>(null)
  const [pinTick, setPinTick] = useState(0)
  const [titleTick, setTitleTick] = useState(0)
  const [showRename, setShowRename] = useState(false)
  const [showDiff, setShowDiff] = useState(false)
  const [diffScope, setDiffScope] = useState<DiffPanelScope>({ kind: "all" })
  const [diffInitialPath, setDiffInitialPath] = useState<string | null>(null)
  const [showCollabFlow, setShowCollabFlow] = useState(false)
  const [collabSwarms, setCollabSwarms] = useState<SwarmSession[]>([])
  const [showSubagents, setShowSubagents] = useState(false)
  const [selectedSubagentId, setSelectedSubagentId] = useState<string | null>(null)
  const [collabSettingsTick, setCollabSettingsTick] = useState(0)
  const [installedSkillCommands, setInstalledSkillCommands] = useState<string[]>([])
  const [skillPreview, setSkillPreview] = useState<Skill[]>([])
  const [skillPreviewStale, setSkillPreviewStale] = useState(false)
  const skillRequestRef = useRef(0)
  const [pendingDeleteSession, setPendingDeleteSession] =
    useState<PendingDeleteSession | null>(null)
  const [pendingRemoveProjectId, setPendingRemoveProjectId] = useState<
    string | null
  >(null)
  const { gitStatus, acceptGitStatus, diffPatch, diffPatchLoading, diffPatchError, refreshWorktreeDiff } =
    useProjectWorktree(project?.cwd, selectedSessionId, sidebarRefreshKey, showDiff && diffScope.kind === "all")
  const composerDraftsRef = useRef(new ComposerDraftStore())
  const apiProfileKeyRef = useRef(currentApiProfileKey())
  const apiLaunchProfileKeyRef = useRef(currentApiLaunchProfileKey())
  const returnViewRef = useRef<ReturnView>("chat")
  const settingsEntryTargetRef = useRef<ChatReturnTarget | null>(null)
  const desktop = useComputerUse(activeConversationKey, sessionId,
    (id) => runningSessionsRef.current.has(id),
    (key, id) => viewOwnerRef.current.key === key && activeRuntimeIdRef.current === id && viewOwnerRef.current.token === switchTokenRef.current)
  const streamingRefsCacheRef = useRef<{
    key: string
    value: Array<{ projectId: string; sessionId: string }>
  }>({ key: "", value: [] })
  const waitingRefsCacheRef = useRef<{
    key: string
    value: Array<{ projectId: string; sessionId: string }>
  }>({ key: "", value: [] })
  useEffect(() => {
    installedSkillCommandsRef.current = installedSkillCommands
  }, [installedSkillCommands])

  const applyInstalledSkills = useCallback((skills: Skill[]) => {
    const commands = slashCommandsFromSkills(skills)
    installedSkillCommandsRef.current = commands
    setInstalledSkillCommands(commands)
  }, [])

  const refreshInstalledSkills = useCallback(async () => {
    const request = ++skillRequestRef.current
    try {
      const skills = await listSkills(project?.cwd ?? null)
      if (request !== skillRequestRef.current) return
      setSkillPreview(skills)
      setSkillPreviewStale(false)
      applyInstalledSkills(skills)
    } catch (error) {
      if (request !== skillRequestRef.current) return
      setSkillPreviewStale(true)
      console.warn("读取技能列表失败:", error)
    }
  }, [applyInstalledSkills, project?.cwd])

  useEffect(() => {
    void refreshInstalledSkills()
  }, [refreshInstalledSkills])

  useEffect(() => subscribeSettingsBus("plugins", () => { void refreshInstalledSkills() }), [refreshInstalledSkills])

  const rememberComposerDraft = useCallback(
    (key: string | undefined, next: ComposerDraft) => {
      if (!key) return
      composerDraftsRef.current.set(key, next)
    },
    []
  )

  const deleteSessionRecord = useCallback(async (p: Project, sid: string) => {
    await deleteSessionJsonl(p.cwd, sid)
    unpin(p.id, sid)
    unarchive(p.id, sid)
    setSidebarRefreshKey((k) => k + 1)
  }, [])

  useEffect(() => {
    detectClaudeCli()
      .then(setCliPath)
      .catch((e) => toast.error(`未找到 claude CLI: ${String(e)}`))
    // 一次性迁移：旧版 localStorage 里的明文代理密码 / 第三方 API Key → keychain（keychain 可用时静默执行）
    void migrateLegacyProxyPassword()
    void migrateLegacyThirdPartyApiKeys()
    cleanupManagedGlobalClaudeSettings().catch((error) => {
      console.error("清理旧版第三方 API 全局配置失败:", error)
      toast.warning("旧版第三方 API 全局配置清理失败", {
        description: String(error)
      })
    })
    const settings = loadSettings()
    applyPermissionModeState(settings.defaultPermissionMode, "default")
    if (settings.autoCheckUpdate) {
      void checkForAppUpdate({ silent: true })
    }
    void seedPlanUsage()
    const list = listProjects()
    setProjects(list)
    if (list.length > 0) setProject((cur) => cur ?? list[0])
  }, [])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (isEditableShortcutTarget(e.target)) return
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "o") {
        e.preventDefault()
        returnViewRef.current = "chat"
        settingsEntryTargetRef.current = null
        setShowSettings(false)
        setShowPlugins(false)
        setShowHistory(false)
        setShowAdd(true)
      }
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [])

  // Settings 里改 defaultModel/defaultEffort，或 syncEffortToGlobal 写回 ~/.claude/settings.json
  // 之后，App 缓存的 globalDefault 需要刷新；当前没有会话级覆盖时，Composer
  // 也要跟着新默认值走，否则新会话会继续使用旧的非空 composerPrefs。
  useEffect(() => {
    let refreshSeq = 0
    const applyDefaultComposer = (next: ComposerPrefs) => {
      setGlobalDefault(next)
      const currentDefault = fallbackComposerPrefsForApiProfile(
        currentApiProfileKey(),
        next
      )
      if (sessionComposerRef.current) return
      setComposerPrefs(currentDefault)
      const activeRuntimeId = activeRuntimeIdRef.current
      const activeRun = activeRuntimeId
        ? runningSessionsRef.current.get(activeRuntimeId)
        : null
      const activeRunDefault = activeRun
        ? fallbackComposerPrefsForApiProfile(activeRun.apiProfileKey, next)
        : null
      if (activeRun && !activeRun.sessionComposer && activeRunDefault) {
        const changed = !sameComposerPrefs(activeRun.composerPrefs, activeRunDefault)
        activeRun.composerPrefs = activeRun.owner.composerPrefs = activeRunDefault
        if (changed) refreshActiveComposerRuntime()
      }
    }
    const refreshComposerDefaults = () => {
      const seq = ++refreshSeq
      loadGlobalDefault(project?.cwd)
        .then((next) => {
          if (seq === refreshSeq) applyDefaultComposer(next)
        })
        .catch((error) => {
          console.error("刷新 Composer 默认配置失败:", error)
        })
    }
    const refreshAppSettings = () => {
      const settings = loadSettings()
      if (permissionModeSourceRef.current === "default") {
        applyPermissionModeState(settings.defaultPermissionMode, "default")
      }
      const activeRuntimeId = activeRuntimeIdRef.current
      let shouldRefreshActiveRun = false
      let updatedRunningSession = false
      for (const run of runningSessionsRef.current.values()) {
        if (run.permissionModeSource !== "default") continue
        if (run.permissionMode === settings.defaultPermissionMode) continue
        run.permissionMode = settings.defaultPermissionMode
        updatedRunningSession = true
        if (run.runtimeId === activeRuntimeId) {
          shouldRefreshActiveRun = true
        }
      }
      if (updatedRunningSession) {
        setRunningTick((tick) => tick + 1)
      }
      if (shouldRefreshActiveRun) {
        refreshActiveComposerRuntime("默认权限模式已刷新，下一次发送会使用新配置")
      }
    }
    const clearProfileBoundLaunchPrefs = (profileKey: string) => {
      sessionComposerRef.current = null
      setSessionComposer(null)
      setComposerPrefs(
        fallbackComposerPrefsForApiProfile(profileKey, globalDefault)
      )
    }
    const refreshThirdPartyApi = () => {
      const previousProfileKey = apiProfileKeyRef.current
      const nextProfileKey = currentApiProfileKey()
      const previousLaunchProfileKey = apiLaunchProfileKeyRef.current
      const nextLaunchProfileKey = currentApiLaunchProfileKey()
      apiProfileKeyRef.current = nextProfileKey
      apiLaunchProfileKeyRef.current = nextLaunchProfileKey
      setThirdPartyApiVersion((version) => version + 1)
      if (previousProfileKey === nextProfileKey && previousLaunchProfileKey === nextLaunchProfileKey) return
      if (previousProfileKey !== nextProfileKey) {
        clearProfileBoundLaunchPrefs(nextProfileKey)
        const runtimeId = activeRuntimeIdRef.current
        const run = runtimeId ? runningSessionsRef.current.get(runtimeId) : null
        if (run?.streaming || (run && run.pendingPermissionRequestIds.size > 0)) {
          pendingApiRuntimeRefreshRef.current = true
          toast.warning(
            "当前请求继续使用原连接，下次发送切换供应商"
          )
        } else if (runtimeId) {
          refreshActiveApiRuntime(
            "供应商已切换，下次发送生效"
          )
        } else {
          pendingApiRuntimeRefreshRef.current = false
          pendingComposerRuntimeRefreshRef.current = false
          toast.info(
            "供应商已切换，下次发送生效"
          )
        }
        setSidebarRefreshKey((k) => k + 1)
      } else {
        clearProfileBoundLaunchPrefs(nextProfileKey)
        refreshActiveApiRuntime("供应商配置已更新，下次发送生效")
      }
      refreshComposerDefaults()
      // Unrelated settings saves must not query the usage API.
      if (previousProfileKey !== nextProfileKey) {
        planUsage.clear()
        void seedPlanUsage()
      }
    }
    const off1 = subscribeSettingsBus("settings", refreshAppSettings)
    const off2 = subscribeSettingsBus("composerPrefs", refreshComposerDefaults)
    const off3 = subscribeSettingsBus("thirdPartyApi", refreshThirdPartyApi)
    const off4 = subscribeSettingsBus("settings", () => {
      setCollabSettingsTick((t) => t + 1)
      if (!loadSettings().promptSuggestionsEnabled) for (const run of runningSessionsRef.current.values()) run.suggestionTracker.setEnabled(false)
      setRunningTick((tick) => tick + 1)
    })
    const off5 = subscribeSettingsBus("oauthUsage", () => {
      // A quota reset keeps account/runtime ownership, but invalidates cached numbers.
      planUsage.invalidateUsage()
      void planUsage.refresh({ force: true })
    })
    return () => {
      refreshSeq++
      off1()
      off2()
      off3()
      off4()
      off5()
    }
  }, [
    applyDefaultPermissionModeState,
    applyPermissionModeState,
    closeRunningSession,
    refreshActiveApiRuntime,
    refreshActiveComposerRuntime,
    project?.cwd,
    globalDefault
  ])

  if (!checkpointControllerRef.current) checkpointControllerRef.current = new CheckpointRewindController({
    preview: previewSessionRewind, rewind: rewindSessionFiles,
    isCurrent: (target) => {
      const run = runningSessionsRef.current.get(target.runtimeId)
      return target.generation === switchTokenRef.current && viewOwnerRef.current.key === target.conversationKey
        && activeRuntimeIdRef.current === target.runtimeId && !!run && run.owner.key === target.conversationKey
        && !run.streaming && !run.interrupting && !run.configurationUpdate && !run.pendingPermissionRequestIds.size
        && ![...coordinatorRef.current.tasks.values()].some((task) => task.conversationKey === target.conversationKey && isActiveInput(task))
        && run.apiLaunchProfileKey === currentApiLaunchProfileKey()
        && run.state.entries.some((entry) => entry.kind === "message" && checkpointMessageId(entry) === target.userMessageId)
    },
    canFork: (target) => runningSessionsRef.current.get(target.runtimeId)?.capabilities?.forkSession === "supported",
    fork: async (target) => {
      const run = runningSessionsRef.current.get(target.runtimeId)
      if (!run?.jsonlSessionId || run.capabilities?.forkSession !== "supported") throw new Error("原会话尚未确认支持分支")
      const events = await readSessionTranscript(target.cwd, run.jsonlSessionId) as Array<ClaudeEvent & { uuid?: string }>
      if (target.generation !== switchTokenRef.current || activeRuntimeIdRef.current !== target.runtimeId) throw new Error("原会话已变化")
      const index = events.findIndex((event) => event.type === "user" && event.uuid === target.userMessageId)
      const anchor = events.slice(0, Math.max(index, 0)).reverse().find((event) => event.type === "assistant" && event.uuid)
      if (index < 0 || !anchor?.uuid) throw new Error("无法确认该输入之前的分支位置")
      const fork = { sourceId: run.jsonlSessionId, resumeAt: anchor.uuid }
      const sourceState = run.state
      const input = sourceState.entries.find((entry) => entry.kind === "message" && entry.transcriptUuid === target.userMessageId)
      if (input?.kind !== "message") throw new Error("原用户消息已不在当前记录中")
      checkpointBranchPreparingRef.current = true
      try {
      await closeRunningSession(target.runtimeId, { preserveConversationState: true })
      if (target.generation !== switchTokenRef.current || viewOwnerRef.current.key !== target.conversationKey) throw new Error("会话已变化，未准备新分支")
      const token = ++switchTokenRef.current
      const key = crypto.randomUUID()
      viewOwnerRef.current = { token, projectId: run.project.id, key }
      pendingForkRef.current = fork
      const restored = reduce(sourceState, { kind: "truncate_after_message", messageId: input.id })
      const next = { ...restored, entries: restored.entries.filter((entry) => entry.kind !== "system_init"), pendingInputs: [] }
      const owner: ConversationOwner = { ...run.owner, key, sessionId: null, runtimeId: null, state: next, selectedSessionMeta: null,
        reviewDiffs: [], composerPrefs: cloneComposerPrefs(run.owner.composerPrefs), sessionComposer: run.owner.sessionComposer ? cloneComposerPrefs(run.owner.sessionComposer) : null, fork }
      ownersRef.current.set(key, owner)
      selectedSessionIdRef.current = null; setSelectedSessionId(null); setSelectedSessionMeta(null)
      stateRef.current = next; dispatch({ kind: "replace_state", state: next }); setReviewDiffs([])
      setRunningTick((tick) => tick + 1)
      } finally { checkpointBranchPreparingRef.current = false }
    }
  })
  useEffect(() => { if (!checkpointBranchPreparingRef.current) checkpointControllerRef.current?.invalidate("已切换对话，请重新预览") }, [activeConversationKey, sessionId])

  const openAllDiff = useCallback((path?: string | null) => {
    setDiffScope({ kind: "all" })
    setDiffInitialPath(path ?? null)
    setShowSubagents(false)
    setShowCollabFlow(false)
    setShowDiff(true)
  }, [])

  const openSubagents = useCallback((agentId: string | null = null) => {
    setShowDiff(false)
    setShowCollabFlow(false)
    setSelectedSubagentId(agentId)
    setShowSubagents(true)
  }, [])

  const handleSubagentsOpenChange = useCallback((open: boolean) => {
    setShowSubagents(open)
    if (!open) setSelectedSubagentId(null)
  }, [])

  const openReviewDiff = useCallback(
    (review: ReviewRunDiff, path?: string | null) => {
      setDiffScope({ kind: "review", review })
      setDiffInitialPath(path ?? null)
      setShowSubagents(false)
      setShowCollabFlow(false)
      setShowDiff(true)
    },
    []
  )

  const selectDiffReview = useCallback(
    (id: string | null) => {
      setDiffInitialPath(null)
      if (!id) {
        setDiffScope({ kind: "all" })
        return
      }
      const review = reviewDiffs.find((item) => item.id === id)
      if (review) setDiffScope({ kind: "review", review })
    },
    [reviewDiffs]
  )

  const canUseCollaboration = useCallback(() => {
    if (!loadCollabSettings().enabled) {
      setSettingsSection("collaboration")
      setShowSettings(true)
      toast.info("请先在设置中启用协同；启用后对新会话生效")
      return false
    }
    if ((activeRuntimeIdRef.current ?? sessionIdRef.current) && !collabMcpEnabledRef.current) {
      toast.warning("当前 Claude 会话未加载协同 MCP；请新建会话后再使用协同")
      return false
    }
    return true
  }, [])

  const send = useCallback((text: string, images: ImagePayload[], documents: DocumentPayload[], options: SendOptions = {}): SubmitOutcome => {
    if (!project) return { kind: "rejected", reason: "请先选择项目" }
    if (!text.trim() && !images.length && !documents.length && !options.payload?.prepare) return { kind: "rejected", reason: "输入为空" }
    const command = text.trim()
    const slash = options.bypassPreprocess ? null : parseCommand(text)
    if (slash?.name === "swarm") {
      if (!canUseCollaboration()) return { kind: "cancelled" }
      if (!slash.arguments && !images.length && !documents.length && !options.payload?.prepare) {
        setCollaborationMode("swarm")
        return { kind: "local_action" }
      }
    }
    if (!options.bypassPreprocess && ["/clear", "/reset", "/permissions"].includes(command)) {
      if (images.length || documents.length || options.payload?.prepare) { toast.info("本地命令不能携带附件"); return { kind: "cancelled" } }
      if (command === "/permissions") { setSettingsSection("config"); setShowSettings(true) }
      else {
        setCollaborationMode(false)
        coordinatorRef.current.stop(viewOwnerRef.current.key)
        const oldRuntime = activeRuntimeIdRef.current
        if (oldRuntime) void closeRunningSession(oldRuntime, { preserveConversationState: true })
        ++switchTokenRef.current
        viewOwnerRef.current = { token: switchTokenRef.current, projectId: project.id, key: crypto.randomUUID() }
        stateRef.current = reducerInit(); dispatch({ kind: "reset" })
        setReviewDiffs([]); setSelectedSessionId(null); selectedSessionIdRef.current = null; setSelectedSessionMeta(null)
        applyDefaultPermissionModeState()
      }
      return { kind: "local_action" }
    }
    // A reused runtime owns one coordinator queue. Its result listener also
    // closes over this owner, so returning to it must not create another key.
    const activeRun = activeRuntimeIdRef.current ? runningSessionsRef.current.get(activeRuntimeIdRef.current) : undefined
    const runtimeOwner = activeRun?.project.id === project.id ? activeRun.owner : undefined
    const key = runtimeOwner?.key ?? viewOwnerRef.current.key
    if (runtimeOwner) viewOwnerRef.current = { token: switchTokenRef.current, projectId: project.id, key }
    let owner = runtimeOwner ?? ownersRef.current.get(key)
    if (!owner) {
      owner = { key, project, sessionId: selectedSessionIdRef.current, runtimeId: activeRuntimeIdRef.current,
        state: stateRef.current, selectedSessionMeta, reviewDiffs, composerPrefs, sessionComposer,
        permissionMode: planMode ? "plan" : sessionPermissionMode, permissionModeSource: permissionModeSourceRef.current,
        profileRevision: currentApiLaunchProfileKey(), fork: pendingForkRef.current }
      ownersRef.current.set(key, owner)
    }
    owner.composerPrefs = { ...composerPrefs }; owner.sessionComposer = sessionComposer; owner.permissionMode = planMode ? "plan" : sessionPermissionMode
    // Capture intent for each submission; queued requests do not silently adopt later settings.
    owner.state = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId)?.state ?? owner.state : stateRef.current
    if (options.mode === "guide") {
      const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
      if (run?.streaming && (run.capabilities?.midTurnInput !== "supported" || run.interrupting)) { toast.info("当前会话暂不能引导，请使用排队发送"); return { kind: "rejected", reason: "引导不可用" } }
    }
    // A prior Stop pauses the existing queue, not the next fresh conversation turn.
    const queue = coordinatorRef.current.queueState(key)
    if (!activeRun?.interrupting && queue.reason === "user_stop" && !queue.pendingCount) coordinatorRef.current.resumeQueue(key)
    const requestedMode = slash?.name === "swarm" ? "swarm" : options.collaborationMode ?? (!options.bypassPreprocess && collaborationMode)
    const outcome = coordinatorRef.current.submit({ conversationKey: key, mode: options.mode, context: { providerId: loadThirdPartyApiStore().activeProviderId, owner, options: { ...options }, collaborationMode: requestedMode, computerUseEnabled: computerUse.isEnabled(), authorizationRevision: currentAuthorizationRevision(), composerPrefs: cloneComposerPrefs(composerPrefs), sessionComposer, permissionMode: planMode ? "plan" : sessionPermissionMode }, payload: options.payload ?? { text, images, documents },
      profileRevision: currentApiLaunchProfileKey(), sourceDraftRevision: options.sourceDraftRevision ?? 0, draftKey: options.draftKey })
    if (outcome.kind === "registered_in_ui") setCollaborationMode(false)
    return outcome
  }, [project, selectedSessionMeta, reviewDiffs, composerPrefs, sessionComposer, planMode, sessionPermissionMode, collaborationMode, canUseCollaboration, applyDefaultPermissionModeState, closeRunningSession])

  const hasLaterExecution = (task: SubmittedInput<InputContext>) => {
    if (task.timings.writeStarted === undefined) return false
    const entries = task.context.owner.state.entries
    const index = entries.findIndex((e) => e.kind === "message" && e.id === task.messageId)
    return entries.slice(index + 1).some((e) => e.kind === "message" && (e.role === "assistant" || e.role === "user" && ["acknowledged", "responded", "awaiting_ack", "writing", "delivery_unknown"].includes(e.deliveryState ?? "")))
  }
  const selectedRetryContext = (task: SubmittedInput<InputContext>, selection: "current" | "original"): InputContext | undefined => {
    if (selection === "current" && viewOwnerRef.current.key !== task.conversationKey) {
      toast.warning("请回到此对话后选择发送配置")
      return undefined
    }
    if (selection === "original" && (currentApiLaunchProfileKey(task.context.providerId) !== task.profileRevision
      || currentAuthorizationRevision() !== task.context.authorizationRevision)) {
      toast.warning("原提供商或授权配置已更改，无法恢复；请按当前配置重试")
      return undefined
    }
    return {
      ...task.context, approvedCommand: undefined, cliBlocks: undefined,
      options: { ...task.context.options, cliBlocks: undefined, payload: undefined },
      providerId: selection === "current" ? loadThirdPartyApiStore().activeProviderId : task.context.providerId,
      composerPrefs: cloneComposerPrefs(selection === "current" ? currentUiIntentRef.current.composerPrefs : task.context.composerPrefs),
      sessionComposer: selection === "current" ? sessionComposerRef.current : task.context.sessionComposer,
      permissionMode: selection === "current" ? currentUiIntentRef.current.permissionMode : task.context.permissionMode,
      authorizationRevision: currentAuthorizationRevision(), allowOriginalConfiguration: selection === "original"
    }
  }
  const retrySubmittedInput = async (task: SubmittedInput<InputContext>, selection: "current" | "original", payload?: InputPayload) => {
    const context = selectedRetryContext(task, selection)
    if (!context) return
    const profileRevision = currentApiLaunchProfileKey(context.providerId)
    const targetChanged = context.providerId !== task.context.providerId || profileRevision !== task.profileRevision
      || context.permissionMode !== task.context.permissionMode
    if (targetChanged && !(await confirmInputAction("按当前配置重试", `尚未发送的原文与附件将发送到：\n${submissionTargetLabel(context)}`, "按此配置重试"))) return
    // The choice must remain the same across the optional target confirmation.
    if (viewOwnerRef.current.key !== task.conversationKey || currentApiLaunchProfileKey(context.providerId) !== profileRevision) return
    coordinatorRef.current.retryWithContext(task.messageId, { context, profileRevision, payload })
  }
  const editSubmittedMessage = (id: string) => {
    const task = coordinatorRef.current.tasks.get(id)
    const key = activeComposerDraftKey
    if (!task || !key || task.conversationKey !== viewOwnerRef.current.key) return
    const payload = coordinatorRef.current.withdraw(id)
    if (!payload) { toast.info("此消息已开始发送，无法取回编辑"); return }
    const draft = restoreInputToDraft(composerDraftsRef.current.get(key) ?? emptyComposerDraft(), payload)
    rememberComposerDraft(key, draft)
    setExternalComposerDraft({ key, draft })
    if (payload.pendingNames?.length) toast.info("附件准备失败，请重新添加", { description: payload.pendingNames.join("、") })
  }

  const retryUserMessage = useCallback(async (messageId: string, selection: "current" | "original" = "current") => {
    const coordinator = coordinatorRef.current
    const task = coordinator.tasks.get(messageId)
    const resend = (source: SubmittedInput<InputContext>, context: InputContext) => {
      const outcome = coordinator.submit({ conversationKey: source.conversationKey, sourceDraftRevision: 0, payload: source.payloadRef,
        profileRevision: currentApiLaunchProfileKey(context.providerId), context })
      if (outcome.kind === "registered_in_ui") coordinator.resumeInput(outcome.messageId)
    }
    if (task && hasLaterExecution(task)) {
      if (await confirmInputAction("作为新请求重新发送", "此消息之后已有执行记录。重新发送会保留原历史和文件变更，并追加一条新请求。", "发送新请求")) {
        const context = selectedRetryContext(task, selection)
        if (!context) return
        resend(task, context)
      }
      return
    }
    if (task && ["failed", "cancelled", "paused", "queued"].includes(task.deliveryState)) { await retrySubmittedInput(task, selection); return }
    if (task?.deliveryState === "delivery_unknown") {
      const context = selectedRetryContext(task, selection)
      if (!context) return
      if (await confirmInputAction("再次发送可能重复执行", `无法确定原请求是否已被接收。请先检查现有记录；再次发送会作为新请求保留原消息。\n发送到：${submissionTargetLabel(context)}`, "再次发送")) {
        resend(task, context)
      }
      return
    }
    const retryOwner = switchTokenRef.current
    const receipt = sentInputsRef.current.get(messageId)
    let item: RetryInput | undefined
    if (!project) return
    if (streaming) { toast.warning("请先停止当前轮次"); return }
    const sourceState = stateRef.current
    const sourceId = selectedSessionIdRef.current ?? findInitSessionId(sourceState)
    const entry = sourceState.entries.find((entry) => entry.kind === "message" && entry.id === messageId)
    const transcriptMessageId = entry?.kind === "message" ? entry.transcriptUuid ?? receipt?.attemptId ?? messageId : receipt?.attemptId ?? messageId
    if (!item && entry?.kind === "message" && sourceId) {
      try {
        const events = await readSessionTranscript(project.cwd, sourceId)
        if (retryOwner !== switchTokenRef.current) return
        item = retryInputFromTranscript(events.find((event) => (event as { uuid?: string }).uuid === transcriptMessageId), entry) ?? undefined
      } catch (error) { toast.error(`读取原始输入失败：${String(error)}`); return }
    }
    if (!item) { toast.warning("原始输入或完整附件不可用，请从本地恢复区取回"); return }
    const notSent = entry?.kind === "message" && entry.deliveryState === "failed"
    const accepted = await confirmInputAction(notSent ? "重新发送未送达输入" : "在新分支重新执行", notSent
      ? "将重新提交保存的原文与附件，现有历史保持不变。"
      : "原会话和代码文件保持不变。已经执行过的操作可能再次发生，请先检查记录。", "继续")
    if (!accepted || retryOwner !== switchTokenRef.current) return
    try {
      let fork: { sourceId: string; resumeAt: string } | null = null
      if (!notSent && sourceId) {
        const events = await readSessionTranscript(project.cwd, sourceId) as Array<ClaudeEvent & { uuid?: string }>
        if (retryOwner !== switchTokenRef.current) return
        const index = events.findIndex((event) => event.uuid === transcriptMessageId)
        if (index < 0 && sourceState.entries.some((entry) => entry.kind === "message" && entry.role === "assistant")) {
          toast.warning("无法确认历史分支位置，原记录保持不变。请从恢复区取回输入并选择会话后发送。")
          return
        }
        const previous = events.slice(0, Math.max(0, index)).reverse().find((event) => event.type === "assistant" && event.uuid)
        if (previous?.uuid) {
          if ((await claudeCapabilities()).forkSession !== "supported") { toast.warning("当前 CLI 尚未确认支持历史分支，原记录已保留"); return }
          fork = { sourceId, resumeAt: previous.uuid }
        }
      }
      if (retryOwner !== switchTokenRef.current) return
      const runtime = activeRuntimeIdRef.current
      if (runtime) await closeRunningSession(runtime, { preserveConversationState: true })
      if (retryOwner !== switchTokenRef.current) return
      if (!notSent) {
        ++switchTokenRef.current
        viewOwnerRef.current = { token: switchTokenRef.current, projectId: project.id, key: crypto.randomUUID() }
        pendingForkRef.current = fork
        selectedSessionIdRef.current = null
        setSelectedSessionId(null)
        setSelectedSessionMeta(null)
        const truncated = fork ? reduce(sourceState, { kind: "truncate_after_message", messageId }) : reducerInit()
        const next = { ...truncated, entries: truncated.entries.filter((entry) => entry.kind !== "system_init") }
        stateRef.current = next
        dispatch({ kind: "replace_state", state: next })
        setReviewDiffs([])
      }
      const outcome = await send(item.text, item.images, item.documents, item.collaborationMode
        ? { collaborationMode: item.collaborationMode }
        : { bypassPreprocess: true, cliBlocks: item.cliBlocks })
      if (outcome.kind !== "registered_in_ui") {
        pendingForkRef.current = null
        if (!activeRuntimeIdRef.current) {
          selectedSessionIdRef.current = sourceId
          setSelectedSessionId(sourceId)
          stateRef.current = sourceState
          dispatch({ kind: "replace_state", state: sourceState })
        }
        toast.info("输入仍保存在本地恢复区，原会话未修改")
      }
    } catch (error) { pendingForkRef.current = null; toast.error(`重新执行失败，原历史保留：${String(error)}`) }
  }, [project, streaming, send, closeRunningSession, confirmInputAction])

  const handlePermissionModeChange = useCallback(
    (mode: AppSettings["defaultPermissionMode"]) => {
      const changed = mode !== sessionPermissionMode || (mode === "plan") !== planMode
      applyPermissionModeState(mode, "session")
      const activeRuntimeId = activeRuntimeIdRef.current
      const activeRun = activeRuntimeId
        ? runningSessionsRef.current.get(activeRuntimeId)
        : null
      if (activeRun) {
        activeRun.permissionMode = mode
        activeRun.permissionModeSource = "session"
        activeRun.owner.permissionMode = mode
        activeRun.owner.permissionModeSource = "session"
      }
      writeCurrentPermissionModeSidecar(mode)
      if (changed) {
        refreshActiveComposerRuntime("权限模式已刷新，下一次发送会使用新配置")
      }
    },
    [
      applyPermissionModeState,
      planMode,
      refreshActiveComposerRuntime,
      sessionPermissionMode,
      writeCurrentPermissionModeSidecar
    ]
  )

  const handlePlanModeChange = useCallback(
    (enabled: boolean) => {
      if (enabled) {
        handlePermissionModeChange("plan")
        return
      }
      const mode = loadSettings().defaultPermissionMode
      const changed = mode !== sessionPermissionMode || planMode
      applyPermissionModeState(mode, "default")
      const activeRuntimeId = activeRuntimeIdRef.current
      const activeRun = activeRuntimeId
        ? runningSessionsRef.current.get(activeRuntimeId)
        : null
      if (activeRun) {
        activeRun.permissionMode = mode
        activeRun.permissionModeSource = "default"
      }
      writeCurrentPermissionModeSidecar(null)
      if (changed) {
        refreshActiveComposerRuntime("权限模式已恢复默认，下一次发送会使用新配置")
      }
    },
    [
      applyPermissionModeState,
      handlePermissionModeChange,
      planMode,
      refreshActiveComposerRuntime,
      sessionPermissionMode,
      writeCurrentPermissionModeSidecar
    ]
  )

  const handleCollaborationModeChange = useCallback((enabled: boolean) => {
    if (!enabled || canUseCollaboration()) setCollaborationMode(enabled)
  }, [canUseCollaboration])

  const onProjectAdded = useCallback(
    async (p: Project) => {
      const token = ++switchTokenRef.current
      await detachActiveSession()
      if (token !== switchTokenRef.current) return
      viewOwnerRef.current = { token, projectId: p.id, key: crypto.randomUUID() }
      stateRef.current = reducerInit()
      dispatch({ kind: "reset" })
      setReviewDiffs([])
      setProject(p)
      setSelectedSessionId(null)
      setSelectedSessionMeta(null)
      sessionComposerRef.current = null
      setSessionComposer(null)
      setComposerPrefs(currentComposerDefault(globalDefault))
      applyDefaultPermissionModeState()
      setProjects(listProjects())
      returnViewRef.current = "chat"
      settingsEntryTargetRef.current = null
      setShowSettings(false)
      setShowPlugins(false)
      setShowHistory(false)
      toast.success(`项目「${p.name}」已添加`)
    },
    [applyDefaultPermissionModeState, detachActiveSession, globalDefault]
  )

  const handleRemove = useCallback((id: string) => {
    setPendingRemoveProjectId(id)
  }, [])

  const performRemoveProject = useCallback(async () => {
    const id = pendingRemoveProjectId
    if (!id) return
    await stopRunningSessionsForProject(id)
    removeProjectStore(id)
    setProjects(listProjects())
    if (project?.id === id) {
      setProject(null)
      setSelectedSessionId(null)
      setSelectedSessionMeta(null)
      sessionComposerRef.current = null
      setSessionComposer(null)
      setComposerPrefs(currentComposerDefault(globalDefault))
      applyDefaultPermissionModeState()
      dispatch({ kind: "reset" })
      setReviewDiffs([])
    }
    setPendingRemoveProjectId(null)
    toast.success("项目已从列表移除")
  }, [
    applyDefaultPermissionModeState,
    pendingRemoveProjectId,
    project,
    stopRunningSessionsForProject,
    globalDefault
  ])

  const pendingRemoveProject = useMemo(
    () =>
      pendingRemoveProjectId
        ? projects.find((p) => p.id === pendingRemoveProjectId)
        : null,
    [pendingRemoveProjectId, projects]
  )

  const newConversation = useCallback(async () => {
    const token = ++switchTokenRef.current
    await detachActiveSession()
    if (token !== switchTokenRef.current) return
    viewOwnerRef.current = { token, projectId: project?.id ?? "", key: crypto.randomUUID() }
    stateRef.current = reducerInit()
    selectedSessionIdRef.current = null
    dispatch({ kind: "reset" })
    setReviewDiffs([])
    setSelectedSessionId(null)
    setSelectedSessionMeta(null)
    // 新对话清掉会话级覆盖，回到当前 API profile 的默认 Composer。
    sessionComposerRef.current = null
    setSessionComposer(null)
    setComposerPrefs(currentComposerDefault(globalDefault))
    applyDefaultPermissionModeState()
    setCollaborationMode(false)
  }, [applyDefaultPermissionModeState, detachActiveSession, globalDefault, project?.id])

  const openSettings = useCallback((section: string = "general") => {
    if (!showSettings) {
      returnViewRef.current = showPlugins
        ? "plugins"
        : showHistory
          ? "history"
          : "chat"
      settingsEntryTargetRef.current =
        !showPlugins && !showHistory && project && selectedSessionMeta
          ? { kind: "session", project, session: selectedSessionMeta }
          : null
    }
    setChatReturnTarget(null)
    setSidebarVisible(true)
    setShowPlugins(false)
    setShowHistory(false)
    setSettingsSection(typeof section === "string" ? section : "general")
    setShowSettings(true)
  }, [project, selectedSessionMeta, showPlugins, showHistory, showSettings])

  const openPlugins = useCallback(() => {
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setSidebarVisible(true)
    setShowSettings(false)
    setShowHistory(false)
    setShowPlugins(true)
  }, [])

  const openHistory = useCallback(() => {
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setSidebarVisible(true)
    setShowSettings(false)
    setShowPlugins(false)
    setShowHistory(true)
  }, [])

  // 就被定义，但 openSettings 在更下方（这里）定义，直接闭包引用会触发 TS
  // "used before declaration"。同步到 ref 即可。
  useEffect(() => {
    openSettingsRef.current = openSettings
  }, [openSettings])

  const returnToChat = useCallback(() => {
    const target = chatReturnTarget ?? settingsEntryTargetRef.current
    const returnView: ReturnView = target ? "chat" : returnViewRef.current
    const currentProjectId = project?.id ?? null
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setShowSettings(false)
    setShowPlugins(returnView === "plugins")
    setShowHistory(returnView === "history")
    if (target?.kind === "session") {
      setShowPlugins(false)
      setShowHistory(false)
      if (currentProjectId === target.project.id && selectedSessionIdRef.current === target.session.id) return
      void switchSession(target.project, target.session)
    } else if (target?.kind === "project") {
      setShowPlugins(false)
      setShowHistory(false)
      if (currentProjectId === target.project.id && selectedSessionId === null) {
        return
      }
      void switchProject(target.project)
    }
  }, [
    chatReturnTarget,
    project?.id,
    selectedSessionId,
    switchProject,
    switchSession
  ])

  const selectProjectFromSettings = useCallback(
    (p: Project) => {
      setChatReturnTarget({ kind: "project", project: p })
    },
    []
  )

  const selectSessionFromSettings = useCallback(
    (p: Project, s: SessionMeta) => {
      setChatReturnTarget({ kind: "session", project: p, session: s })
    },
    []
  )

  // 临时对话：不绑定用户项目，cwd 为设置里的临时目录（默认 <安装目录>/.claudinal/chats）。
  const startScratchConversation = useCallback(async () => {
    const token = switchTokenRef.current
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setShowSettings(false)
    setShowPlugins(false)
    setShowHistory(false)
    try {
      const dir = loadSettings().scratchDir?.trim() || (await scratchDefaultDir())
      await createDir(dir)
      if (switchTokenRef.current !== token) return
      const scratch = addProject(dir, "scratch")
      setProjects(listProjects())
      await switchProject(scratch)
    } catch (error) {
      if (switchTokenRef.current === token) toast.error(`无法打开临时对话目录：${String(error)}`)
    }
  }, [switchProject])

  const newConversationFromChrome = useCallback(() => {
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setShowSettings(false)
    setShowPlugins(false)
    setShowHistory(false)
    void newConversation()
  }, [newConversation])

  const addProjectFromChrome = useCallback(() => {
    returnViewRef.current = "chat"
    settingsEntryTargetRef.current = null
    setChatReturnTarget(null)
    setShowSettings(false)
    setShowPlugins(false)
    setShowHistory(false)
    setShowAdd(true)
  }, [])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (isEditableShortcutTarget(e.target)) return
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "n") {
        e.preventDefault()
        if (e.shiftKey) void startScratchConversation()
        else newConversationFromChrome()
      }
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [newConversationFromChrome, startScratchConversation])

  const clearProject = useCallback(async () => {
    const token = ++switchTokenRef.current
    await detachActiveSession()
    if (token !== switchTokenRef.current) return
    dispatch({ kind: "reset" })
    setReviewDiffs([])
    setProject(null)
    setSelectedSessionId(null)
    setSelectedSessionMeta(null)
    sessionComposerRef.current = null
    setSessionComposer(null)
    setComposerPrefs(currentComposerDefault(globalDefault))
    applyDefaultPermissionModeState()
  }, [applyDefaultPermissionModeState, detachActiveSession, globalDefault])

  const deleteCurrentSession = useCallback(() => {
    if (!project) return
    const target = selectedSessionId ?? findInitSessionId(state)
    if (!target) {
      toast.error("当前没有会话，无法删除")
      return
    }
    const sessionMeta =
      selectedSessionMeta?.id === target ? selectedSessionMeta : null
    setPendingDeleteSession({
      project,
      sessionId: target,
      title: sessionMeta
        ? sessionDisplayTitle(sessionMeta, project.cwd)
        : getSessionTitle(target) ?? target.slice(0, 8)
    })
  }, [project, selectedSessionId, selectedSessionMeta, state])

  const requestDeleteSession = useCallback(
    (targetProject: Project, session: SessionMeta) => {
      setPendingDeleteSession({
        project: targetProject,
        sessionId: session.id,
        title: sessionDisplayTitle(session, targetProject.cwd)
      })
    },
    []
  )

  const performDelete = useCallback(async () => {
    const target = pendingDeleteSession
    if (!target) return
    const currentSessionId =
      selectedSessionIdRef.current ?? findInitSessionId(stateRef.current)
    const deletingCurrent =
      project?.id === target.project.id && currentSessionId === target.sessionId
    if (deletingCurrent) ++switchTokenRef.current
    try {
      await stopRunningSessionForJsonl(target.project, target.sessionId)
      await deleteSessionRecord(target.project, target.sessionId)
      composerDraftsRef.current.deleteSession(target.project.id, target.sessionId)
      setPendingDeleteSession(null)
      if (deletingCurrent) {
        activeRuntimeIdRef.current = null
        sessionIdRef.current = null
        selectedSessionIdRef.current = null
        setSessionId(null)
        setStreaming(false)
        dispatch({ kind: "reset" })
        setReviewDiffs([])
        setSelectedSessionId(null)
        setSelectedSessionMeta(null)
        sessionComposerRef.current = null
        setSessionComposer(null)
        setComposerPrefs(currentComposerDefault(globalDefault))
        applyDefaultPermissionModeState()
        setShowRename(false)
        setShowDiff(false)
        setCollaborationMode(false)
      }
      toast.success("会话已删除")
    } catch (e) {
      toast.error(`删除失败: ${String(e)}`)
    }
  }, [
    applyDefaultPermissionModeState,
    deleteSessionRecord,
    pendingDeleteSession,
    project,
    stopRunningSessionForJsonl,
    globalDefault
  ])

  const archiveCurrentSession = useCallback(async () => {
    if (!project) return
    const target = selectedSessionId ?? findInitSessionId(state)
    if (!target) {
      toast.error("当前没有会话，无法归档")
      return
    }
    const willArchive = !isArchived(project.id, target)
    toggleArchive(project.id, target)
    if (willArchive) {
      // 归档时自动取消置顶，避免置顶区出现一个其实已经隐藏的会话
      unpin(project.id, target)
      await stopRunningSessionForJsonl(project, target)
      dispatch({ kind: "reset" })
      setReviewDiffs([])
      setSelectedSessionId(null)
      setSelectedSessionMeta(null)
      sessionComposerRef.current = null
      setSessionComposer(null)
      setComposerPrefs(currentComposerDefault(globalDefault))
      applyDefaultPermissionModeState()
      toast.success("会话已归档")
    } else {
      toast.success("已取消归档")
    }
    setSidebarRefreshKey((k) => k + 1)
  }, [
    applyDefaultPermissionModeState,
    project,
    selectedSessionId,
    state,
    stopRunningSessionForJsonl,
    globalDefault
  ])

  const empty = state.entries.length === 0
  const jsonlSessionId = selectedSessionId ?? findInitSessionId(state)
  const activeSubagents = state.subagents.agents
  const activeRunningSubagentCount = runningSubagentCount(state.subagents)
  const activeComposerDraftKey = project
    ? composerDraftsRef.current.keyFor(project.id, jsonlSessionId, activeConversationKey)
    : undefined
  const activeComposerDraft = activeComposerDraftKey
    ? composerDraftsRef.current.get(activeComposerDraftKey)
    : undefined
  const handleComposerDraftChange = useCallback(
    (next: ComposerDraft) => {
      rememberComposerDraft(activeComposerDraftKey, next)
    },
    [activeComposerDraftKey, rememberComposerDraft]
  )
  const viewedSessionKey = project && jsonlSessionId ? sidebarSessionKey(project.id, jsonlSessionId) : null
  viewedSessionKeyRef.current = viewedSessionKey
  useEffect(() => {
    // 窗口聚焦且正在查看该会话即视为已读
    const clearViewed = () => {
      const key = viewedSessionKeyRef.current
      if (key && document.hasFocus() && unreadCompletionsRef.current.delete(key)) syncUnreadBadge()
    }
    clearViewed()
    window.addEventListener("focus", clearViewed)
    return () => window.removeEventListener("focus", clearViewed)
  }, [viewedSessionKey, syncUnreadBadge])
  useEffect(() => subscribeSettingsBus("settings", () => {
    if (loadSettings().completionNotify || unreadCompletionsRef.current.size === 0) return
    unreadCompletionsRef.current.clear()
    syncUnreadBadge()
  }), [syncUnreadBadge])
  // 其他仍在运行、排队或等待处理的会话；正在回复的会话没有未完成输入，也要算在内
  const backgroundConversations: BackgroundConversationItem[] = [...new Map([
    ...ownersRef.current.values(),
    ...[...runningSessionsRef.current.values()].map((run) => run.owner)
  ].map((owner) => [owner.key, owner])).values()].flatMap((owner) => {
    if (owner.key === activeConversationKey) return []
    const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
    // Stopped inputs retain their recovery data, but no longer represent
    // background work or a decision the user still needs to make.
    const tasks = [...coordinatorRef.current.tasks.values()].filter((task) => task.conversationKey === owner.key
      && task.deliveryState !== "responded" && task.deliveryState !== "cancelled" && task.runState !== "cancelled"
      && task.pause?.reason !== "user_stop")
    const attention = (run?.pendingPermissionRequestIds.size ?? 0) > 0
      || tasks.some((task) => ["paused", "failed", "delivery_unknown", "needs_confirmation"].includes(task.deliveryState)
        || task.runState === "failed")
    const running = !!run?.streaming || tasks.some((task) => task.runState === "running")
    if (!attention && !running && tasks.length === 0) return []
    const sessionId = owner.sessionId ?? findInitSessionId(owner.state)
    const firstInput = owner.state.entries.flatMap((e) => isAuthoredUserMessage(e) ? [e.rawText || "附件消息"] : [])[0]
    const title = sessionId ? chatTitle(owner.state, owner.project, sessionId, owner.selectedSessionMeta) : firstInput?.slice(0, 40) || "新对话"
    return [{ key: owner.key, title, projectName: owner.project.id !== project?.id ? owner.project.name : undefined,
      status: attention ? "attention" as const : running ? "running" as const : "queued" as const }]
  })
  const streamingJsonlId = streaming ? jsonlSessionId : null
  const streamingSessionRefs = useMemo(() => {
    const refs: Array<{ projectId: string; sessionId: string }> = []
    for (const run of runningSessionsRef.current.values()) {
      if (!run.streaming) continue
      const sid = run.jsonlSessionId
      if (!sid) continue
      refs.push({ projectId: run.project.id, sessionId: sid })
    }
    const key = refs
      .map((r) => `${r.projectId}::${r.sessionId}`)
      .sort()
      .join("|")
    const cache = streamingRefsCacheRef.current
    if (cache.key === key) return cache.value
    streamingRefsCacheRef.current = { key, value: refs }
    return refs
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runningTick])
  const permissionWaitingSessionRefs = useMemo(() => {
    const refs: Array<{ projectId: string; sessionId: string }> = []
    for (const run of runningSessionsRef.current.values()) {
      if (run.runtimeId === sessionId) continue
      if (run.pendingPermissionRequestIds.size === 0) continue
      const sid = run.jsonlSessionId
      if (!sid) continue
      refs.push({ projectId: run.project.id, sessionId: sid })
    }
    const key = refs
      .map((r) => `${r.projectId}::${r.sessionId}`)
      .sort()
      .join("|")
    const cache = waitingRefsCacheRef.current
    if (cache.key === key) return cache.value
    waitingRefsCacheRef.current = { key, value: refs }
    return refs
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runningTick, sessionId])
  const diffCount = countDiffFiles(state.entries)
  const reviewDiffCount = reviewDiffs.reduce(
    (total, review) => total + review.diff.files.length,
    0
  )
  const visibleDiffCount = Math.max(
    diffCount,
    reviewDiffCount,
    gitStatus?.changedFiles ?? 0,
    diffPatch?.files.length ?? 0
  )
  const sessionInit = latestSessionInit(state)
  const runtimeCommandsKnown = !!sessionInit
  const slashCommands = useMemo(() => mergeSlashCommands(APP_COMMANDS, sessionInit?.slashCommands ?? installedSkillCommands),
    [sessionInit, installedSkillCommands])
  const commandDescriptions = useMemo(() => {
    const descriptions: Record<string, string> = Object.create(null)
    for (const skill of skillPreview) {
      if (skill.description) descriptions[skill.name] = skill.description
    }
    return Object.assign(descriptions, sessionInit?.commandDescriptions, {
      swarm: "蜂群协同", clear: "新建对话", reset: "新建对话", permissions: "权限设置"
    })
  }, [sessionInit, skillPreview])
  const activeRun = sessionId ? runningSessionsRef.current.get(sessionId) : undefined
  const selectedRuntimeProfile = currentApiLaunchProfileKey()
  const activeRunMatchesProfile = activeRun?.apiLaunchProfileKey === selectedRuntimeProfile
  const selectedFeatureCapabilities = composerFeatureCapabilities(installedCli, activeRun, selectedRuntimeProfile)
  const runtimeSummaries = useMemo<LiveRuntimeSummary[]>(() => [...runningSessionsRef.current.values()].map((run) => ({
    runtimeId: run.runtimeId, cwd: run.project.cwd, cliFingerprint: run.commandScope.cliFingerprint,
    provider: run.providerLabel, model: run.actualConfig.model ?? run.launchModel ?? "", effort: run.actualConfig.effort ?? run.launchComposerPrefs.effort,
    permissionMode: run.launchPermissionMode, launchMode: "headless stream-json",
    phase: run.pendingPermissionRequestIds.size ? { kind: "permission", since: run.permissionSince ?? run.phase.since } : run.phase,
    reviewState: run.reviewStatus.state, reviewReason: run.reviewStatus.reason, fastModeState: run.actualConfig.fastModeState,
    ultracode: run.actualConfig.ultracode, timings: run.timings,
    selected: { provider: run.providerLabel, model: run.composerPrefs.model, effort: run.composerPrefs.effort,
      permissionMode: run.permissionMode, ultracode: run.composerPrefs.ultracode, fastMode: run.composerPrefs.fastMode }
  })), [runningTick])
  useEffect(() => { publishLiveRuntimeSummaries(runtimeSummaries) }, [runtimeSummaries])
  const activeRuntimeSummary = runtimeSummaries.find((summary) => summary.runtimeId === sessionId)
  const handleRewindMessage = useCallback((message: UIMessage) => {
    const runtimeId = activeRuntimeIdRef.current
    const run = runtimeId ? runningSessionsRef.current.get(runtimeId) : undefined
    const userMessageId = checkpointMessageId(message)
    if (!run || !userMessageId || run.capabilities?.fileCheckpoints !== "supported") return
    void checkpointControllerRef.current?.open({ runtimeId: run.runtimeId, conversationKey: run.owner.key,
      generation: switchTokenRef.current, userMessageId, cwd: run.project.cwd,
      messageLabel: (message.rawText ?? message.blocks.filter((block) => block.type === "text").map((block) => block.type === "text" ? block.text : "").join("\n")).slice(0, 160) || "附件输入" })
  }, [])
  const activeUpstreamStatus = activeRun?.upstreamStatus ?? null
  const activeInterrupting = activeRun?.interrupting ?? false
  const submissionActions: SubmissionActions = {
    payload: (id) => coordinatorRef.current.tasks.get(id)?.payloadRef,
    retry: retryUserMessage,
    retryCurrent: (id) => retryUserMessage(id, "current"),
    retryOriginal: (id) => retryUserMessage(id, "original"),
    canEdit: (id) => coordinatorRef.current.canWithdraw(id),
    edit: editSubmittedMessage,
    cancel: (id) => coordinatorRef.current.cancel(id),
    canDiscard: (id) => coordinatorRef.current.canDiscard(id),
    discard: (id) => { coordinatorRef.current.discard(id) },
    canGuide: (id) => {
      const task = coordinatorRef.current.tasks.get(id)
      const run = task?.context.owner.runtimeId ? runningSessionsRef.current.get(task.context.owner.runtimeId) : undefined
      return task?.deliveryState === "queued" && task.mode !== "guide" && run?.capabilities?.midTurnInput === "supported" && run.streaming && !run.interrupting
    },
    guide: (id) => {
      const task = coordinatorRef.current.tasks.get(id)
      const run = task?.context.owner.runtimeId ? runningSessionsRef.current.get(task.context.owner.runtimeId) : undefined
      if (run?.capabilities?.midTurnInput === "supported" && run.streaming && !run.interrupting) coordinatorRef.current.promote(id)
    },
    guideImmediate: (id) => {
      const task = coordinatorRef.current.tasks.get(id)
      const run = task?.context.owner.runtimeId ? runningSessionsRef.current.get(task.context.owner.runtimeId) : undefined
      return run?.capabilities?.immediateGuide === "supported"
    },
    queueState: (id) => { const task = coordinatorRef.current.tasks.get(id); return task ? coordinatorRef.current.queueState(task.conversationKey) : undefined },
    resumeQueue: (id) => { const task = coordinatorRef.current.tasks.get(id); if (task) coordinatorRef.current.resumeQueue(task.conversationKey) },
    resumeInput: (id) => { coordinatorRef.current.resumeInput(id) }
  }
  const retryableMessageIds = useMemo(
    () => new Set([...collectFailedRetryableMessageIds(state.entries, sentInputsRef.current), ...state.entries.filter((entry) => isAuthoredUserMessage(entry) && entry.blocks.some((block) => block.type === "text" || block.type === "image" || block.type === "attachment")).map((entry) => (entry.kind === "message" ? entry.id : ""))]),
    [state.entries, sentInputVersion]
  )
  const activePermissionRequest =
    permissionRequests.find((request) => request.session_id === sessionId) ??
    null
  const activeUserInputRequest =
    activePermissionRequest && isAskUserQuestionRequest(activePermissionRequest)
      ? activePermissionRequest
      : null
  const activeToolPermissionRequest =
    activePermissionRequest && !activeUserInputRequest
      ? activePermissionRequest
      : null
  void titleTick

  const thirdPartyApiConfig = useMemo(
    () => loadThirdPartyApiConfig(),
    [thirdPartyApiVersion]
  )

  const openaiCompatibleProvider =
    thirdPartyApiConfig.enabled &&
    thirdPartyApiConfig.inputFormat === "openai-chat-completions"

  const modelOptions = useMemo(() => {
    if (!thirdPartyApiConfig.enabled) {
      return [] as Array<{ value: string; label?: string }>
    }
    return providerComposerModelOptions(thirdPartyApiConfig)
  }, [thirdPartyApiConfig])

  const modelOptionValues = useMemo(
    () => new Set(modelOptions.map((option) => option.value)),
    [modelOptions]
  )

  useEffect(() => {
    const shouldKeepModel = (model: string) => {
      return isComposerModelAllowed(
        model,
        modelOptionValues,
        thirdPartyApiConfig.enabled
      )
    }

    setComposerPrefs((cur) =>
      shouldKeepModel(cur.model) ? cur : { ...cur, model: "" }
    )
    setSessionComposer((cur) => {
      if (!cur || shouldKeepModel(cur.model)) return cur
      const next = { ...cur, model: "" }
      return next.effort ? next : null
    })
  }, [modelOptionValues, thirdPartyApiConfig.enabled])

  const projectActions = useMemo(() => {
    if (!project) return []
    return getProjectEnv(loadProjectEnvStore(), project.id).actions ?? []
  }, [project?.id, showSettings])

  const collabEnabled = useMemo(() => {
    void collabSettingsTick
    return loadCollabSettings().enabled
  }, [collabSettingsTick])

  useEffect(() => {
    const cwd = project?.cwd ?? null
    if (!cwd) {
      setCollabSwarms([])
      return
    }
    let disposed = false
    let unlisten: UnlistenFn | null = null

    collabListSwarms(cwd)
      .then((list) => {
        if (!disposed) setCollabSwarms(list)
      })
      .catch((error) => {
        console.error("[collab] failed to load project swarms for header badge:", error)
      })

    onCollabEvent((event) => {
      if (disposed) return
      setCollabSwarms((prev) => reduceCollabBadgeSwarms(prev, event, cwd))
    })
      .then((fn) => {
        if (disposed) fn()
        else unlisten = fn
      })
      .catch((error) => {
        console.error("[collab] failed to listen to collab:event:", error)
      })

    return () => {
      disposed = true
      unlisten?.()
    }
  }, [project?.cwd])

  const { collabActiveCount, collabAttentionCount } = useMemo(() => {
    let active = 0
    let attention = 0
    for (const swarm of collabSwarms) {
      attention += swarm.pendingPermissions.length
      for (const worker of swarm.workers) {
        if (worker.status === "auth_required") {
          attention += 1
        } else if (
          worker.status === "working" ||
          worker.status === "starting" ||
          worker.status === "waiting_permission"
        ) {
          active += 1
        }
      }
    }
    return { collabActiveCount: active, collabAttentionCount: attention }
  }, [collabSwarms])

  return (
    <TooltipProvider>
      <>
        <div className="flex h-screen flex-col bg-background text-foreground">
          <AppChrome
            sidebarVisible={sidebarVisible}
            inSettings={showSettings || showPlugins || showHistory}
            onToggleSidebar={() => setSidebarVisible((v) => !v)}
            onBack={returnToChat}
            onNewConversation={newConversationFromChrome}
            onNewScratchConversation={() => void startScratchConversation()}
            onAddProject={addProjectFromChrome}
            onOpenSettings={openSettings}
          />
          <ComputerUseControllerStrip snapshot={desktop}
            controllerLabel={desktop.status?.controller ? (() => {
              const run = runningSessionsRef.current.get(desktop.status.controller.runtimeId)
              return run ? `${run.project.name} · ${run.selectedSessionMeta ? sessionDisplayTitle(run.selectedSessionMeta, run.project.cwd) : "当前对话"}` : null
            })() : null}
            onShowRuntime={(runtimeId) => {
              const run = runningSessionsRef.current.get(runtimeId)
              if (run) { setShowSettings(false); setShowPlugins(false); setShowHistory(false); void openBackgroundConversation(run.owner.key) }
            }}
            onShowController={desktop.status?.controller && runningSessionsRef.current.has(desktop.status.controller.runtimeId) ? () => {
              const run = runningSessionsRef.current.get(desktop.status!.controller!.runtimeId)
              if (run) { setShowSettings(false); setShowPlugins(false); setShowHistory(false); void openBackgroundConversation(run.owner.key) }
            } : undefined} />
          {showSettings ? (
            <Suspense fallback={<PaneLoader label="正在加载设置…" />}>
              <SettingsWorkspace
	                currentCwd={project?.cwd ?? null}
                slashCommands={sessionInit || !project ? slashCommands : mergeSlashCommands(slashCommands, loadSlashCommandsCache({
                  cwd: project.cwd, cliFingerprint: installedCli.capabilities?.fingerprint ?? "", configuration: selectedRuntimeProfile, generation: slashCommandGeneration()
                }))}
	                sidebarVisible={sidebarVisible}
	                initialSection={settingsSection}
                  onSelectProject={selectProjectFromSettings}
                  onSelectSession={selectSessionFromSettings}
                  onProjectsChanged={() => setProjects(listProjects())}
	              />
            </Suspense>
          ) : (
          <div className="flex min-h-0 flex-1 gap-1.5 bg-sidebar p-1.5 pt-1.5">
            <div
              className="sidebar-pane shrink-0 overflow-hidden"
              data-collapsed={!sidebarVisible || undefined}
              inert={!sidebarVisible}
            >
              <div className="sidebar-pane__inner">
                <Suspense fallback={<SidebarLoader />}>
                  <Sidebar
                    projects={projects}
                    selectedProjectId={project?.id ?? null}
                    selectedSessionId={selectedSessionId}
                    streamingProjectId={streaming ? project?.id ?? null : null}
                    streamingSessionId={streamingJsonlId}
                    streamingSessionRefs={streamingSessionRefs}
                    waitingSessionRefs={permissionWaitingSessionRefs}
                    inPlugins={showPlugins}
                    onSelectProject={(p) => {
                      setShowPlugins(false)
                      setShowHistory(false)
                      switchProject(p)
                    }}
                    onSelectSession={(p, s, target) => {
                      setShowPlugins(false)
                      setShowHistory(false)
                      void navigateSession(p, s, target)
                    }}
                    onDeleteSession={requestDeleteSession}
                    onAdd={() => setShowAdd(true)}
                    onRemove={handleRemove}
                    onNewConversation={() => {
                      setShowPlugins(false)
                      setShowHistory(false)
                      void newConversation()
                    }}
                    onNewScratchConversation={() => void startScratchConversation()}
                    onOpenSettings={() => openSettings()}
                    onOpenPlugins={openPlugins}
                    onOpenHistory={openHistory}
                    refreshKey={sidebarRefreshKey}
                  />
                </Suspense>
              </div>
            </div>

            <div className="flex-1 flex flex-col min-w-0 min-h-0 bg-background rounded-lg border overflow-hidden">
            {showPlugins ? (
              <Suspense fallback={<PaneLoader label="正在加载插件…" />}>
                <PluginsView
                  cwd={project?.cwd ?? null}
                  sessionPlugins={sessionInit?.plugins}
                  onBack={returnToChat}
                  onSkillsChanged={applyInstalledSkills}
                />
              </Suspense>
            ) : showHistory ? (
              <Suspense fallback={<PaneLoader label="正在加载历史…" />}>
                <HistoryView
                  projects={projects}
                  onBack={returnToChat}
                  onSelectSession={(p, s, target) => {
                    setShowHistory(false)
                    void navigateSession(p, s, target)
                  }}
                />
              </Suspense>
            ) : (
              <>
            {project && !empty && (
              <Suspense fallback={null}>
                <ChatHeader
                  key={`hdr-${selectedSessionId ?? sessionId ?? "new"}-${pinTick}-${titleTick}`}
                  project={project}
                  resumeSessionId={selectedSessionId}
                  jsonlSessionId={jsonlSessionId}
                  title={chatTitle(
                    state,
                    project,
                    jsonlSessionId,
                    selectedSessionMeta
                  )}
                  archived={
                    !!jsonlSessionId && isArchived(project.id, jsonlSessionId)
                  }
                  onPinChange={() => setPinTick((t) => t + 1)}
                  onRename={
                    jsonlSessionId ? () => setShowRename(true) : undefined
                  }
                  onArchive={
                    jsonlSessionId ? archiveCurrentSession : undefined
                  }
                  onDelete={deleteCurrentSession}
                  onShowDiff={() => openAllDiff()}
                  diffCount={visibleDiffCount}
                  onShowCollabFlow={() => {
                    setShowDiff(false)
                    setShowSubagents(false)
                    setShowCollabFlow(true)
                  }}
                  collabEnabled={collabEnabled}
                  collabActiveCount={collabActiveCount}
                  collabAttentionCount={collabAttentionCount}
                  onShowSubagents={() => openSubagents()}
                  subagentCount={activeSubagents.length}
                  runningSubagentCount={activeRunningSubagentCount}
                />
              </Suspense>
            )}

            <BackgroundConversationsBar items={backgroundConversations} onOpen={(key) => { void openBackgroundConversation(key) }} />
            <div className="flex min-h-0 flex-1 flex-col">
              {loadingSession ? (
                <div className="flex-1 min-h-0 grid place-items-center"><BuddyLoader /></div>
              ) : empty ? (
                <div className="flex min-h-0 flex-1 items-center justify-center overflow-y-auto px-6 py-10">
                  <Welcome
                    project={project}
                    onAddProject={() => setShowAdd(true)}
                    onStartScratch={() => void startScratchConversation()}
                    suggestions={project && !isScratchProject(project) ? SUGGESTIONS : undefined}
                    onPickSuggestion={(s) => {
                      setDraft(s)
                      setDraftImages([])
                      setDraftDocuments([])
                    }}
                  />
                </div>
              ) : (
                <Suspense fallback={<PaneLoader label="正在加载会话…" />}>
                  <MarkdownCommandsContext.Provider value={slashCommands}>
                  <MessageStream
                    onOpenPermissions={() => openSettings("config")}
                    key={`stream-${activeConversationKey}`}
                    entries={state.entries}
                    streaming={streaming}
                    cwd={project?.cwd ?? null}
                    reviews={reviewDiffs}
                    onShowDiff={openReviewDiff}
                    retryableMessageIds={retryableMessageIds}
                    onRetryMessage={retryUserMessage}
                    onRewindMessage={activeRun?.capabilities?.fileCheckpoints === "supported" && !streaming && !activeRun.configurationUpdate ? handleRewindMessage : undefined}
                    submissionActions={submissionActions}
                    slashCommands={slashCommands}
                    pendingSubagentCount={activeRunningSubagentCount}
                    subagents={activeSubagents}
                    onOpenSubagent={(agentId) => openSubagents(agentId)}
                    navigationRequest={transcriptNavigation?.token === switchTokenRef.current
                      && transcriptNavigation.cwd === project?.cwd && transcriptNavigation.sessionId === jsonlSessionId ? transcriptNavigation.request : null}
                    onNavigationSettled={(requestId, found) => {
                      if (transcriptNavigation?.request.id === requestId && !found) toast.warning("对应消息已不在当前会话记录中")
                      setTranscriptNavigation((current) => current?.request.id === requestId ? null : current)
                    }}
                  />
                  </MarkdownCommandsContext.Provider>
                </Suspense>
              )}
              {/* Keep one Composer mounted when the first event replaces the welcome view. */}
              <div className={cn("shrink-0", (loadingSession || (empty && !project)) && "hidden")}>
                {!!state.pendingInputs?.length && <div className="px-6 pt-2">
                  <QueuedComposerBar messages={state.pendingInputs} actions={submissionActions} />
                </div>}
                {project && projectActions.length > 0 && (
                  <div className="shrink-0 bg-background px-6 pt-2">
                    <div className="mx-auto max-w-3xl xl:max-w-4xl 2xl:max-w-5xl">
                      <Suspense fallback={null}>
                        <ProjectActionsBar
                          cwd={project.cwd}
                          actions={projectActions}
                        />
                      </Suspense>
                    </div>
                  </div>
                )}
                {activeUpstreamStatus && (
                  <div className="shrink-0 bg-background px-6 pt-2">
                    <UpstreamStatusBanner status={activeUpstreamStatus} />
                  </div>
                )}
                <div className="shrink-0 bg-background px-6 pt-2 empty:hidden">
                  {activeRuntimeSummary && <RuntimeStatus summary={activeRuntimeSummary} />}
                  <Suspense fallback={null}>
                    <RunStatusStrip
                      entries={state.entries}
                      streaming={streaming}
                      cwd={project?.cwd ?? null}
                      diffOpen={showDiff}
                      onShowDiff={openAllDiff}
                    />
                  </Suspense>
                </div>
                <div className={cn(empty && "px-6 pb-6 pt-2")}>
                  <div className={cn(empty && "mx-auto max-w-3xl space-y-2 xl:max-w-4xl 2xl:max-w-5xl")}>
                <InputRecovery centered={empty} cwd={project?.cwd} liveMessageIds={[...coordinatorRef.current.tasks.keys()]} activeRuntimeIds={[...runningSessionsRef.current.keys()]}
                  canRestore={() => recoveryViewToken === switchTokenRef.current && activeConversationKey === viewOwnerRef.current.key} onRestore={(input) => {
                  const current = activeComposerDraft
                  setDraft([current?.text, input.text].filter(Boolean).join("\n\n"))
                  setDraftImages([...(current?.images ?? []), ...input.images])
                  setDraftDocuments([...(current?.documents ?? []), ...input.documents])
                }} />
                <Suspense fallback={<ComposerLoader />}>
                  <Composer
                    centered={empty}
                    onSend={send}
                    onStop={stop}
                    streaming={streaming || [...coordinatorRef.current.tasks.values()].some((task) => task.conversationKey === activeConversationKey && isActiveInput(task))}
                    interrupting={activeInterrupting}
                    midTurnSupported={activeRun?.capabilities?.midTurnInput === "supported" && activeRun.streaming}
                    immediateGuide={activeRun?.capabilities?.immediateGuide === "supported"}
                    disabled={!cliPath || !project}
                    draftKey={activeComposerDraftKey}
                    initialDraft={activeComposerDraft}
                    onDraftChange={handleComposerDraftChange}
                    externalDraft={externalComposerDraft && externalComposerDraft.key === activeComposerDraftKey ? externalComposerDraft.draft : undefined}
                    onExternalDraftConsumed={() => setExternalComposerDraft(null)}
                    externalText={draft}
                    externalImages={draftImages}
                    externalDocuments={draftDocuments}
                    onExternalTextConsumed={() => {
                      setDraft("")
                      setDraftImages([])
                      setDraftDocuments([])
                    }}
                    cwd={project?.cwd ?? null}
                    slashCommands={slashCommands}
                    commandDescriptions={commandDescriptions}
                    commandAvailability={runtimeCommandsKnown ? "runtime" : skillPreviewStale ? "stale" : "preview"}
                    planMode={planMode}
                    onPlanModeChange={handlePlanModeChange}
                    permissionMode={sessionPermissionMode}
                    onPermissionModeChange={handlePermissionModeChange}
                    gitStatus={gitStatus}
                    onGitStatusRefresh={acceptGitStatus}
                    onOpenPlugins={openPlugins}
                    collaborationMode={!!collaborationMode}
                    onCollaborationModeChange={handleCollaborationModeChange}
                    oauthUsage={isOfficialApi() && (!activeRun || activeRun.apiProfileKey === "official") ? planUsageSnapshot.usage : null}
                    promptSuggestion={activeRun && activeRuntimeIdRef.current === activeRun.runtimeId ? activeRun.suggestionTracker.current?.text ?? null : null}
                    onAcceptPromptSuggestion={(text) => {
                      if (!activeRun || activeRuntimeIdRef.current !== activeRun.runtimeId
                        || viewOwnerRef.current.key !== activeRun.owner.key
                        || runningSessionsRef.current.get(activeRun.runtimeId) !== activeRun
                        || activeRun.suggestionTracker.current?.text.trim() !== text) return false
                      activeRun.suggestionTracker.dismiss()
                      setRunningTick((tick) => tick + 1)
                      return true
                    }}
                    streamSamples={activeRun?.streamMetrics.samples}
                    contextPanel={activeRun && <AgentFeaturesPanel
                      key={activeRun.runtimeId}
                      usage={liveContextUsage(activeRun.state.entries, activeRun.contextSummary, activeRun.actualConfig.model ?? activeRun.launchModel, activeRun.apiProfileKey === "official")}
                      context={activeRun.contextSummary} contextCapability={activeRun.capabilities?.contextUsageSummary}
                      contextLoading={activeRun.contextLoading} contextError={activeRun.contextError} onRefreshContext={refreshContextSummary}
                      compactBoundary={activeRun.compactBoundary} compactSupported={runtimeCommandsKnown && slashCommands.includes("compact")}
                      compacting={activeRun.compacting} busy={streaming || !!activeRun.configurationUpdate || !!activeRun.pendingPermissionRequestIds.size
                        || [...coordinatorRef.current.tasks.values()].some((task) => task.conversationKey === activeConversationKey && isActiveInput(task))}
                      onCompact={(raw) => { void send(raw, [], []) }} onOpenHistory={(boundary) => {
                        if (boundary.sessionId !== jsonlSessionId || !project) return
                        setHistoryPreview({ id: crypto.randomUUID(), cwd: project.cwd, sessionId: boundary.sessionId, target: compactHistoryTarget(boundary) })
                      }}
                    />}
                    model={composerPrefs.model}
                    effort={composerPrefs.effort}
                    ultracode={composerPrefs.ultracode}
                    enableWorkflows={composerPrefs.enableWorkflows}
                    fastMode={composerPrefs.fastMode}
                    autoCompactWindow={composerPrefs.autoCompactWindow}
                    modelCapabilities={activeRunMatchesProfile ? activeRun?.modelCatalog?.capabilities : undefined}
                    canonicalModels={activeRunMatchesProfile ? activeRun?.canonicalModels : undefined}
                    actualConfig={activeRunMatchesProfile ? activeRun?.actualConfig : undefined}
                    actualProviderLabel={activeRun?.providerLabel}
                    configurationPending={!!activeRun && (!activeRunMatchesProfile || !!activeRun.configurationUpdate || !sameComposerPrefs(composerPrefs, activeRun.launchComposerPrefs))}
                    featureCapabilities={selectedFeatureCapabilities}
                    onModelEffortChange={handleModelEffortChange}
                    modelOptions={activeRunMatchesProfile && activeRun?.modelCatalog ? activeRun.modelCatalog.options : modelOptions}
                    restrictModelOptions={thirdPartyApiConfig.enabled}
                    availableEffortLevels={effortLevels}
                    openaiCompatibleProvider={openaiCompatibleProvider}
                    globalDefault={thirdPartyApiConfig.enabled ? EMPTY_COMPOSER_PREFS : globalDefault}
                    sessionPrefs={sessionComposer}
                  />
                </Suspense>
                    {empty && project && (
                      <div className="flex justify-start">
                        <Suspense fallback={null}>
                          <ProjectPicker
                            projects={projects}
                            current={project}
                            onSelect={(p) => {
                              if (p.id !== project?.id) switchProject(p)
                            }}
                            onAdd={() => setShowAdd(true)}
                            onClear={clearProject}
                          />
                        </Suspense>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            </div>
              </>
            )}
            </div>
          </div>
          )}
        </div>

        {showAdd && (
          <Suspense fallback={null}>
            <AddProjectDialog
              open={showAdd}
              onOpenChange={setShowAdd}
              onAdded={onProjectAdded}
            />
          </Suspense>
        )}
        {jsonlSessionId && (
          <Suspense fallback={null}>
            <RenameSessionDialog
              open={showRename}
              onOpenChange={setShowRename}
              initial={getSessionTitle(jsonlSessionId) ?? ""}
              onSubmit={(t) => {
                setSessionTitle(jsonlSessionId, t)
                setTitleTick((n) => n + 1)
                setSidebarRefreshKey((n) => n + 1)
                toast.success(t.trim() ? "标题已保存" : "已恢复默认标题")
              }}
            />
          </Suspense>
        )}
        {pendingDeleteSession && (
          <Suspense fallback={null}>
            <ConfirmDialog
              open={!!pendingDeleteSession}
              onOpenChange={(open) => {
                if (!open) setPendingDeleteSession(null)
              }}
              title="删除会话"
              destructive
              confirmText="删除"
              description={
                <span>
                  将永久删除会话「
                  <span className="font-medium">
                    {pendingDeleteSession.title}
                  </span>
                  」{" "}
                  <code className="font-mono text-xs">
                    {pendingDeleteSession.sessionId.slice(0, 8)}
                  </code>{" "}
                  的 jsonl 文件，此操作不可恢复。
                </span>
              }
              onConfirm={performDelete}
            />
          </Suspense>
        )}
        {pendingRemoveProjectId && (
          <Suspense fallback={null}>
            <ConfirmDialog
              open={!!pendingRemoveProjectId}
              onOpenChange={(v) => !v && setPendingRemoveProjectId(null)}
              title="从列表移除项目"
              destructive
              confirmText="移除"
              description={
                pendingRemoveProject ? (
                  <span>
                    项目「
                    <span className="font-medium">{pendingRemoveProject.name}</span>
                    」会从侧边栏移除，但磁盘文件与历史会话不会删除。
                  </span>
                ) : null
              }
              onConfirm={performRemoveProject}
            />
          </Suspense>
        )}
        {showDiff && (
          <Suspense fallback={null}>
            <DiffOverview
              open={showDiff}
              onOpenChange={(value) => {
                setShowDiff(value)
                if (!value) {
                  setDiffInitialPath(null)
                  setDiffScope({ kind: "all" })
                }
              }}
              entries={diffScope.kind === "review" ? [] : state.entries}
              gitStatus={diffScope.kind === "review" ? null : gitStatus}
              worktreeDiff={diffScope.kind === "review" ? null : diffPatch}
              snapshotDiffs={
                diffScope.kind === "review"
                  ? [diffScope.review.diff]
                  : reviewDiffs.map((review) => review.diff)
              }
              worktreeDiffLoading={
                diffScope.kind === "review" ? false : diffPatchLoading
              }
              worktreeDiffError={
                diffScope.kind === "review" ? null : diffPatchError
              }
              cwd={project?.cwd ?? null}
              initialFilePath={diffInitialPath}
              title={diffScope.kind === "review" ? "本轮文件 diff" : "文件 diff"}
              reviews={reviewDiffs}
              selectedReviewId={
                diffScope.kind === "review" ? diffScope.review.id : null
              }
              onSelectReview={selectDiffReview}
              onRefresh={() => void refreshWorktreeDiff()}
            />
          </Suspense>
        )}
        {showCollabFlow && (
          <Suspense fallback={null}>
            <CollaborationFlow
              open={showCollabFlow}
              onOpenChange={setShowCollabFlow}
              cwd={project?.cwd ?? null}
              currentSessionId={jsonlSessionId}
              currentPermissionMode={planMode ? "plan" : sessionPermissionMode}
            />
          </Suspense>
        )}
        {showSubagents && (
          <Suspense fallback={null}>
            <SubagentsPanel
              open={showSubagents}
              onOpenChange={handleSubagentsOpenChange}
              agents={activeSubagents}
              cwd={project?.cwd ?? null}
              sessionId={jsonlSessionId}
              selectedAgentId={selectedSubagentId}
              onSelectedAgentChange={setSelectedSubagentId}
              onNavigateToMainTool={(toolUseId) => {
                if (!project || !jsonlSessionId) return
                setShowSubagents(false)
                setTranscriptNavigation({ cwd: project.cwd, sessionId: jsonlSessionId, token: switchTokenRef.current,
                  request: { id: crypto.randomUUID(), target: { toolUseId } } })
              }}
            />
          </Suspense>
        )}
        {historyPreview && <TranscriptHistoryPreview key={historyPreview.id} request={historyPreview} onClose={() => setHistoryPreview(null)} />}
        {pendingClaudeWorkspaceTrust && (
          <Suspense fallback={null}>
            <ClaudeWorkspaceTrustDialog
              open
              info={pendingClaudeWorkspaceTrust.info}
              onCancel={() => settleClaudeWorkspaceTrust(false)}
              onTrust={trustPendingClaudeWorkspace}
            />
          </Suspense>
        )}
        {activeUserInputRequest && (
          <Suspense fallback={null}>
            <UserInputDialog
              request={activeUserInputRequest}
              canSettle={() => !!activeUserInputRequest && permissionReceiptsRef.current.isPending(activeUserInputRequest.session_id, activeUserInputRequest.request_id)}
              onSettled={(id) => activeUserInputRequest && settlePermissionRequest(activeUserInputRequest.session_id, id)}
            />
          </Suspense>
        )}
        {inputConfirmation && (
          <Suspense fallback={null}>
            <ConfirmDialog open onOpenChange={(open) => { if (!open) settleInputAction(false) }}
              title={inputConfirmation.title} description={inputConfirmation.description}
              confirmText={inputConfirmation.confirmText} onConfirm={() => settleInputAction(true)} />
          </Suspense>
        )}
        {activeToolPermissionRequest && (
          <Suspense fallback={null}>
            <PermissionDialog
              request={activeToolPermissionRequest}
              canSettle={() => !!activeToolPermissionRequest && permissionReceiptsRef.current.isPending(activeToolPermissionRequest.session_id, activeToolPermissionRequest.request_id)}
              onSettled={(id) => activeToolPermissionRequest && settlePermissionRequest(activeToolPermissionRequest.session_id, id)}
            />
          </Suspense>
        )}
        <CheckpointRewindDialog controller={checkpointControllerRef.current} />
        {!showSettings && !showPlugins && !showHistory && desktop.conversationKey === activeConversationKey && desktop.runtimeId === sessionId && desktop.pending
          && !activePermissionRequest && !pendingClaudeWorkspaceTrust && !inputConfirmation && <ComputerUsePermissionDialog
            key={`${desktop.pending.runtimeId}:${desktop.pending.requestId}:${desktop.pending.generation}:${desktop.viewEpoch}`}
            request={desktop.pending} viewEpoch={desktop.viewEpoch} />}
        <Toaster />
      </>
    </TooltipProvider>
  )
}

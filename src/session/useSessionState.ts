import { SubmissionCoordinator, type SubmissionAdapter } from "@/lib/submissionCoordinator"
import { inputMetadataPatch } from "@/lib/inputMetadata"
import { useEffect, useReducer, useRef, useState, useCallback } from "react"
import { patchSessionSidecar, type PermissionRequestPayload, type SessionMeta } from "@/lib/ipc"
import type { ReviewRunDiff } from "@/lib/diff"
import { isDeferredTextEvent } from "@/lib/framePublication"
import { reduceRuntimePhase } from "@/lib/runtimeStatus"
import type { CheckpointRewindController } from "@/lib/checkpoints"
import type { TranscriptNavigationRequest } from "@/lib/transcriptNavigation"
import { PermissionRequestReceipts } from "@/lib/permissionRequestReceipts"
import { loadSettings, type AppSettings } from "@/lib/settings"
import { EMPTY_COMPOSER_PREFS, type ComposerPrefs } from "@/lib/composerPrefs"
import type { CollaborationMode } from "@/lib/collabSettings"
import { reduce, init as reducerInit, type Action as ReducerAction, type State as ReducerState } from "@/lib/reducer"
import { subagentRegistryBusy } from "@/lib/subagents"
import type { Project } from "@/lib/projects"
import type { SessionPermissionModeSource } from "@/lib/sessionPermissionMode"
import type { SentInput, ConversationOwner, InputContext, RunningSession } from "@/session/types"

export type SessionState = ReturnType<typeof useSessionState>

export function useSessionState() {
  const [state, dispatch] = useReducer(reduce, undefined, reducerInit)
  const [sessionId, setSessionId] = useState<string | null>(null)
  const [streaming, setStreaming] = useState(false)
  const [project, setProject] = useState<Project | null>(null)
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null)
  const [selectedSessionMeta, setSelectedSessionMeta] =
    useState<SessionMeta | null>(null)
  const [transcriptNavigation, setTranscriptNavigation] = useState<{ cwd: string; sessionId: string; token: number; request: TranscriptNavigationRequest } | null>(null)
  const [planMode, setPlanMode] = useState(false)
  const [collaborationMode, setCollaborationMode] = useState<CollaborationMode>(false)
  const [sessionPermissionMode, setSessionPermissionMode] =
    useState<AppSettings["defaultPermissionMode"]>("default")
  const [composerPrefs, setComposerPrefs] = useState<ComposerPrefs>({
    model: "",
    effort: ""
  })
  // 启动时一次性读到的全局默认（settings.json + app settings），用于：
  // 1) 新会话的初始值
  // 2) Picker 显示"默认值"提示
  const [globalDefault, setGlobalDefault] = useState<ComposerPrefs>(
    EMPTY_COMPOSER_PREFS
  )
  // claude --help 动态解析的 effort 档位（空数组 = 回退内置清单）
  const [effortLevels, setEffortLevels] = useState<string[]>([])
  const [sessionComposer, setSessionComposer] = useState<ComposerPrefs | null>(
    null
  )

  const [sidebarRefreshKey, setSidebarRefreshKey] = useState(0)
  const [loadingSession, setLoadingSession] = useState(false)
  const [runningTick, setRunningTick] = useState(0)
  const [reviewDiffs, setReviewDiffs] = useState<ReviewRunDiff[]>([])
  const [permissionRequests, setPermissionRequests] = useState<
    PermissionRequestPayload[]
  >([])
  const [sentInputVersion, setSentInputVersion] = useState(0)
  const stateRef = useRef<ReducerState>(reducerInit())
  const sessionIdRef = useRef<string | null>(null)
  const selectedSessionIdRef = useRef<string | null>(null)
  const activeRuntimeIdRef = useRef<string | null>(null)
  const runningSessionsRef = useRef<Map<string, RunningSession>>(new Map())
  const sentInputsRef = useRef<Map<string, SentInput>>(new Map())
  const sessionComposerRef = useRef<ComposerPrefs | null>(null)
  const permissionModeSourceRef =
    useRef<SessionPermissionModeSource>("default")
  const collabMcpEnabledRef = useRef(false)
  const installedSkillCommandsRef = useRef<string[]>([])
  const switchTokenRef = useRef(0)
  const ownersRef = useRef(new Map<string, ConversationOwner>())
  const permissionReceiptsRef = useRef(new PermissionRequestReceipts())
  const checkpointControllerRef = useRef<CheckpointRewindController | null>(null)
  const checkpointBranchPreparingRef = useRef(false)
  const viewOwnerRef = useRef({ token: -1, projectId: "", key: "" })
  if (viewOwnerRef.current.token !== switchTokenRef.current || viewOwnerRef.current.projectId !== (project?.id ?? "")) {
    const known = [...ownersRef.current.values()].find((owner) => owner.project.id === project?.id && selectedSessionId && owner.sessionId === selectedSessionId)
    viewOwnerRef.current = { token: switchTokenRef.current, projectId: project?.id ?? "", key: known?.key ?? crypto.randomUUID() }
  }
  const activeConversationKey = viewOwnerRef.current.key
  const recoveryViewToken = switchTokenRef.current
  const currentUiIntentRef = useRef({ key: activeConversationKey, composerPrefs, permissionMode: planMode ? "plan" : sessionPermissionMode })
  currentUiIntentRef.current = { key: activeConversationKey, composerPrefs, permissionMode: planMode ? "plan" : sessionPermissionMode }
  const submissionAdapterRef = useRef<SubmissionAdapter<InputContext>>(null!)
  const coordinatorRef = useRef<SubmissionCoordinator<InputContext>>(null!)
  if (!coordinatorRef.current) coordinatorRef.current = new SubmissionCoordinator<InputContext>({
    captureAttemptContext: (context) => submissionAdapterRef.current.captureAttemptContext?.(context),
    changed: (task) => submissionAdapterRef.current.changed(task),
    persist: (task) => submissionAdapterRef.current.persist(task),
    prepare: (task) => submissionAdapterRef.current.prepare(task),
    write: (task) => submissionAdapterRef.current.write(task),
    settled: (task) => submissionAdapterRef.current.settled(task),
    archived: (receipt) => submissionAdapterRef.current.archived?.(receipt),
    removed: (task) => submissionAdapterRef.current.removed?.(task),
    restorePayload: (id) => submissionAdapterRef.current.restorePayload?.(id) ?? Promise.resolve(undefined)
  })
  const pruneClosedConversationOwners = useCallback(() => {
    const reusable = [...ownersRef.current.values()].filter((owner) => owner.key !== viewOwnerRef.current.key
      && !owner.runtimeId && coordinatorRef.current.canReleaseConversation(owner.key))
    for (const owner of reusable.slice(0, Math.max(0, reusable.length - 16))) {
      if (coordinatorRef.current.releaseConversation(owner.key)) ownersRef.current.delete(owner.key)
    }
  }, [])
  const pendingApiRuntimeRefreshRef = useRef(false)
  const pendingComposerRuntimeRefreshRef = useRef(false)
  const refreshContextSummaryRef = useRef<() => void>(() => {})
  const pendingForkRef = useRef<{ sourceId: string; resumeAt: string } | null>(null)

  useEffect(() => {
    stateRef.current = state
  }, [state])

  useEffect(() => {
    selectedSessionIdRef.current = selectedSessionId
  }, [selectedSessionId])

  useEffect(() => {
    sessionComposerRef.current = sessionComposer
  }, [sessionComposer])

  const rememberSentInput = useCallback((input: SentInput) => {
    const map = sentInputsRef.current
    map.set(input.localId, input)
    if (map.size > 200) {
      const first = map.keys().next().value
      if (first) map.delete(first)
    }
    setSentInputVersion((version) => version + 1)
  }, [])

  const applyPermissionModeState = useCallback(
    (
      mode: AppSettings["defaultPermissionMode"],
      source: SessionPermissionModeSource
    ) => {
      permissionModeSourceRef.current = source
      setSessionPermissionMode(mode)
      setPlanMode(mode === "plan")
    },
    []
  )

  const applyDefaultPermissionModeState = useCallback(() => {
    applyPermissionModeState(loadSettings().defaultPermissionMode, "default")
  }, [applyPermissionModeState])

  const flushRunningActions = useCallback((run: RunningSession) => { run.publication?.flush() }, [])
  const applyRunningAction = useCallback((run: RunningSession, action: ReducerAction) => {
    // Reduce the authoritative domain exactly once. React receives only snapshots.
    run.state = reduce(run.state, action)
    run.owner.state = run.state
    if (activeRuntimeIdRef.current === run.runtimeId) stateRef.current = run.state
    if (action.kind === "event") {
      const phase = reduceRuntimePhase(run.phase, action.event)
      if (phase !== run.phase) { run.phase = phase; setRunningTick((tick) => tick + 1) }
    }
    if (action.kind === "event" && isDeferredTextEvent(action.event)) run.publication?.defer()
    else run.publication?.immediate()
    if (run.jsonlSessionId && (action.kind === "submitted_input" || action.kind === "user_local" || action.kind === "delivery_changed" || action.kind === "runtime_exited" || (action.kind === "event" && action.event.type === "user"))) {
      void patchSessionSidecar(run.project.cwd, run.jsonlSessionId, inputMetadataPatch(run.state)).catch((error) => console.warn("input metadata persistence failed", error))
    }
  }, [])

  const syncRunningSessionStreaming = useCallback((run: RunningSession) => {
    const next = run.turnActive || subagentRegistryBusy(run.subagents)
    if (run.streaming === next) return
    run.streaming = next
    if (activeRuntimeIdRef.current === run.runtimeId) {
      setStreaming(next)
    }
    setRunningTick((tick) => tick + 1)
  }, [])

  const setRunningSessionTurnActive = useCallback(
    (run: RunningSession, next: boolean) => {
      run.turnActive = next
      syncRunningSessionStreaming(run)
    },
    [syncRunningSessionStreaming]
  )

  return {
    state, dispatch, sessionId, setSessionId, streaming, setStreaming, project, setProject,
    selectedSessionId, setSelectedSessionId, selectedSessionMeta, setSelectedSessionMeta,
    transcriptNavigation, setTranscriptNavigation, planMode, collaborationMode, setCollaborationMode,
    sessionPermissionMode, composerPrefs, setComposerPrefs, globalDefault, setGlobalDefault,
    effortLevels, setEffortLevels, sessionComposer, setSessionComposer, sidebarRefreshKey,
    setSidebarRefreshKey, loadingSession, setLoadingSession, runningTick, setRunningTick,
    reviewDiffs, setReviewDiffs, permissionRequests, setPermissionRequests,
    sentInputVersion, stateRef, sessionIdRef, selectedSessionIdRef, activeRuntimeIdRef,
    runningSessionsRef, sentInputsRef, sessionComposerRef, permissionModeSourceRef,
    collabMcpEnabledRef, installedSkillCommandsRef, switchTokenRef, ownersRef, permissionReceiptsRef,
    checkpointControllerRef, checkpointBranchPreparingRef, viewOwnerRef, activeConversationKey,
    recoveryViewToken, currentUiIntentRef, submissionAdapterRef, coordinatorRef,
    pruneClosedConversationOwners, pendingApiRuntimeRefreshRef, pendingComposerRuntimeRefreshRef,
    refreshContextSummaryRef, pendingForkRef, rememberSentInput, applyPermissionModeState,
    applyDefaultPermissionModeState, flushRunningActions, applyRunningAction,
    syncRunningSessionStreaming, setRunningSessionTurnActive
  }
}

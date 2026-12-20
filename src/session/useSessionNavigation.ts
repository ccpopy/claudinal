import { restoreInputMetadata, restoreTranscriptInputOrigins } from "@/lib/inputMetadata"
import { useCallback } from "react"
import { toast } from "sonner"
import { readSessionTranscript, readSessionSidecar, type SessionMeta } from "@/lib/ipc"
import { resolveTranscriptTarget, type TranscriptTarget } from "@/lib/transcriptNavigation"
import { parseStoredReviewDiffs } from "@/lib/reviewDiffs"
import { loadSettings } from "@/lib/settings"
import {
  fallbackComposerPrefsForApiProfile, mergeComposerPrefs, pickComposerFromSidecar,
  pickComposerFromTranscript
} from "@/lib/composerPrefs"
import { canUseApiProfileLaunchPrefs } from "@/lib/thirdPartyApi"
import { reduce, init as reducerInit } from "@/lib/reducer"
import type { Project } from "@/lib/projects"
import type { ClaudeEvent } from "@/types/events"
import { pickPermissionModeFromSidecar } from "@/lib/sessionPermissionMode"
import {
  currentApiProfileKey, currentApiLaunchProfileKey, currentComposerDefault,
  sidecarApiLaunchProfileKey
} from "@/session/runtimeSettings"
import type { SessionState } from "@/session/useSessionState"
import type { SessionLifecycle } from "@/session/useSessionLifecycle"

export type SessionNavigation = ReturnType<typeof useSessionNavigation>

export function useSessionNavigation(session: SessionState, lifecycle: SessionLifecycle) {
  const {
    dispatch, setProject, setSelectedSessionId, setSelectedSessionMeta, setTranscriptNavigation,
    setCollaborationMode, setComposerPrefs, globalDefault, setSessionComposer, setLoadingSession,
    setReviewDiffs, stateRef, selectedSessionIdRef, runningSessionsRef, sessionComposerRef,
    switchTokenRef, ownersRef, viewOwnerRef, applyPermissionModeState,
    applyDefaultPermissionModeState
  } = session
  const { closeRunningSession, detachActiveSession, findRunningSession, activateRunningSession } = lifecycle

  const switchProject = useCallback(
    async (next: Project) => {
      const token = ++switchTokenRef.current
      await detachActiveSession()
      if (token !== switchTokenRef.current) return
      viewOwnerRef.current = { token, projectId: next.id, key: crypto.randomUUID() }
      stateRef.current = reducerInit()
      dispatch({ kind: "reset" })
      setReviewDiffs([])
      setProject(next)
      setSelectedSessionId(null)
      selectedSessionIdRef.current = null
      setSelectedSessionMeta(null)
      sessionComposerRef.current = null
      setSessionComposer(null)
      setComposerPrefs(currentComposerDefault(globalDefault))
      applyDefaultPermissionModeState()
      setCollaborationMode(false)
    },
    [applyDefaultPermissionModeState, detachActiveSession, globalDefault]
  )

  const switchSession = useCallback(
    async (p: Project, s: SessionMeta) => {
      const token = ++switchTokenRef.current
      await detachActiveSession()
      if (token !== switchTokenRef.current) return
      const targetOwner = [...ownersRef.current.values()].find((owner) => owner.project.id === p.id && owner.sessionId === s.id)
      viewOwnerRef.current = { token, projectId: p.id, key: targetOwner?.key ?? crypto.randomUUID() }
      selectedSessionIdRef.current = s.id
      setLoadingSession(true)
      setCollaborationMode(false)
      stateRef.current = reducerInit()
      dispatch({ kind: "reset" })
      setReviewDiffs([])
      setProject(p)
      setSelectedSessionId(s.id)
      setSelectedSessionMeta(s)
      const runningSession = findRunningSession(p, s.id)
      if (runningSession) {
        const canUseRunningLaunchConfig = canUseApiProfileLaunchPrefs(
          runningSession.apiLaunchProfileKey,
          currentApiLaunchProfileKey()
        )
        if (
          canUseRunningLaunchConfig ||
          runningSession.streaming ||
          runningSession.pendingPermissionRequestIds.size > 0
        ) {
          runningSession.selectedSessionMeta = s
          activateRunningSession(runningSession)
          setLoadingSession(false)
          return
        }
        try {
          await closeRunningSession(runningSession.runtimeId)
          if (token !== switchTokenRef.current) return
        } catch (error) {
          if (token !== switchTokenRef.current) return
          toast.error(`关闭旧 API 运行会话失败: ${String(error)}`)
          setLoadingSession(false)
          return
        }
      }
      const localOwner = [...ownersRef.current.values()].find((owner) => owner.project.id === p.id && owner.sessionId === s.id)
      if (localOwner) {
        viewOwnerRef.current = { token, projectId: p.id, key: localOwner.key }
        stateRef.current = localOwner.state; dispatch({ kind: "replace_state", state: localOwner.state })
        const canUseOwnerLaunchPrefs = canUseApiProfileLaunchPrefs(localOwner.profileRevision, currentApiLaunchProfileKey())
        const restoredComposer = canUseOwnerLaunchPrefs ? localOwner.sessionComposer : null
        const restoredPrefs = canUseOwnerLaunchPrefs ? localOwner.composerPrefs : fallbackComposerPrefsForApiProfile(currentApiProfileKey(), globalDefault)
        sessionComposerRef.current = restoredComposer
        setReviewDiffs(localOwner.reviewDiffs); setComposerPrefs(restoredPrefs); setSessionComposer(restoredComposer)
        applyPermissionModeState(localOwner.permissionMode, localOwner.permissionModeSource)
        setLoadingSession(false); return
      }
      try {
        const events = (await readSessionTranscript(p.cwd, s.id)) as ClaudeEvent[]
        if (token !== switchTokenRef.current) return
        // sidecar 里持久化的 result 事件追加到末尾，恢复 ✓ 完成 chip
        const sidecar = (await readSessionSidecar(p.cwd, s.id)) as
          | {
              result?: ClaudeEvent
              composer?: { model?: string; effort?: string }
              permissionMode?: unknown
              reviewDiffs?: unknown
            }
          | null
        if (token !== switchTokenRef.current) return
        const sidecarPermissionMode = pickPermissionModeFromSidecar(sidecar)
        applyPermissionModeState(
          sidecarPermissionMode ?? loadSettings().defaultPermissionMode,
          sidecarPermissionMode ? "session" : "default"
        )
        const currentProfileKey = currentApiProfileKey()
        const currentLaunchProfileKey = currentApiLaunchProfileKey()
        const storedLaunchProfileKey = sidecarApiLaunchProfileKey(sidecar)
        const canUseSessionLaunchPrefs = canUseApiProfileLaunchPrefs(
          storedLaunchProfileKey,
          currentLaunchProfileKey
        )
        const merged: ClaudeEvent[] =
          sidecar?.result ? [...events, sidecar.result] : events
        const preparedEvents = restoreTranscriptInputOrigins(merged, sidecar)
        const restored = restoreInputMetadata(reduce(reducerInit(), { kind: "load_transcript", events: preparedEvents }), sidecar)
        dispatch({ kind: "replace_state", state: restored })
        stateRef.current = restored
        setReviewDiffs(parseStoredReviewDiffs(sidecar))
        // 还原会话级 composer 偏好：sidecar 是 GUI 显式选择；没有 sidecar
        // 时从 Claude CLI jsonl 里的 /model、/effort 和 system/init 反推。
        const transcriptPrefs = canUseSessionLaunchPrefs
          ? pickComposerFromTranscript(preparedEvents)
          : null
        const sessionPrefs = mergeComposerPrefs(
          transcriptPrefs,
          canUseSessionLaunchPrefs ? pickComposerFromSidecar(sidecar) : null
        )
        sessionComposerRef.current = sessionPrefs
        setSessionComposer(sessionPrefs)
        setComposerPrefs(
          sessionPrefs ??
            fallbackComposerPrefsForApiProfile(currentProfileKey, globalDefault)
        )
      } catch (e) {
        if (token !== switchTokenRef.current) return
        toast.error(`加载会话失败: ${String(e)}`)
      } finally {
        if (token === switchTokenRef.current) setLoadingSession(false)
      }
    },
    [
      applyPermissionModeState,
      detachActiveSession,
      findRunningSession,
      activateRunningSession,
      closeRunningSession,
      globalDefault
    ]
  )

  const navigateSession = useCallback(async (p: Project, s: SessionMeta, target?: TranscriptTarget) => {
    setTranscriptNavigation(null)
    const switching = switchSession(p, s)
    const token = switchTokenRef.current
    await switching
    if (!target || token !== switchTokenRef.current) return
    try {
      const [events, sidecar] = await Promise.all([readSessionTranscript(p.cwd, s.id), readSessionSidecar(p.cwd, s.id)])
      if (token !== switchTokenRef.current) return
      const resolved = resolveTranscriptTarget(restoreTranscriptInputOrigins(events, sidecar), target)
      if (!resolved) { toast.warning("搜索命中的原始消息位置已不可用，请在会话中查看"); return }
      setTranscriptNavigation({ cwd: p.cwd, sessionId: s.id, token, request: { id: crypto.randomUUID(), target: resolved } })
    } catch (error) {
      if (token === switchTokenRef.current) toast.error(`读取命中消息位置失败：${String(error)}`)
    }
  }, [switchSession])

  const openBackgroundConversation = async (key: string) => {
    const owner = ownersRef.current.get(key) ?? [...runningSessionsRef.current.values()].find((run) => run.owner.key === key)?.owner
    if (!owner) return
    const token = ++switchTokenRef.current
    await detachActiveSession()
    if (token !== switchTokenRef.current) return
    viewOwnerRef.current = { token, projectId: owner.project.id, key: owner.key }
    // This in-memory switch supersedes any pending transcript read.
    setLoadingSession(false)
    setCollaborationMode(false)
    setProject(owner.project); setSelectedSessionId(owner.sessionId); selectedSessionIdRef.current = owner.sessionId
    setSelectedSessionMeta(owner.selectedSessionMeta); setReviewDiffs(owner.reviewDiffs)
    applyPermissionModeState(owner.permissionMode, owner.permissionModeSource)
    const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
    if (run) activateRunningSession(run)
    else {
      const canUseOwnerLaunchPrefs = canUseApiProfileLaunchPrefs(owner.profileRevision, currentApiLaunchProfileKey())
      const restoredComposer = canUseOwnerLaunchPrefs ? owner.sessionComposer : null
      const restoredPrefs = canUseOwnerLaunchPrefs ? owner.composerPrefs : fallbackComposerPrefsForApiProfile(currentApiProfileKey(), globalDefault)
      sessionComposerRef.current = restoredComposer
      setComposerPrefs(restoredPrefs); setSessionComposer(restoredComposer)
      stateRef.current = owner.state; dispatch({ kind: "replace_state", state: owner.state })
    }
  }

  return { switchProject, switchSession, navigateSession, openBackgroundConversation }
}

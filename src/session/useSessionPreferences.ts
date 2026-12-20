import { useEffect, useRef, useCallback } from "react"
import { toast } from "sonner"
import { applySessionRuntimeSettings, getSessionContextUsage, readSessionSidecar, patchSessionSidecar } from "@/lib/ipc"
import { normalizeContextUsageSummary } from "@/lib/agentFeatures"
import type { AppSettings } from "@/lib/settings"
import { loadGlobalDefault, patchComposerPrefs, type ComposerPrefs } from "@/lib/composerPrefs"
import { loadThirdPartyApiConfig } from "@/lib/thirdPartyApi"
import type { Project } from "@/lib/projects"
import {
  currentApiLaunchProfileKey, currentComposerDefault, sidecarApiProfileKey, cloneComposerPrefs,
  sameComposerPrefs, hotRuntimePatch, confirmSelection
} from "@/session/runtimeSettings"
import { findInitSessionId } from "@/session/sessionSelectors"
import type { SessionState } from "@/session/useSessionState"
import type { SessionLifecycle } from "@/session/useSessionLifecycle"

export type SessionPreferences = ReturnType<typeof useSessionPreferences>

export function useSessionPreferences(session: SessionState, lifecycle: SessionLifecycle) {
  const {
    project, selectedSessionId, setSelectedSessionId, setComposerPrefs, globalDefault,
    setGlobalDefault, setSessionComposer, setRunningTick, stateRef, sessionIdRef,
    selectedSessionIdRef, activeRuntimeIdRef, runningSessionsRef, sessionComposerRef, ownersRef,
    viewOwnerRef, currentUiIntentRef, coordinatorRef, pendingApiRuntimeRefreshRef,
    pendingComposerRuntimeRefreshRef, refreshContextSummaryRef
  } = session
  const { closeRunningSession } = lifecycle

  const refreshActiveApiRuntime = useCallback(
    (message = "API 配置已刷新，当前会话上下文已保留，下一次发送会使用新配置") => {
      const runtimeId = activeRuntimeIdRef.current ?? sessionIdRef.current
      if (!runtimeId) return
      const run = runningSessionsRef.current.get(runtimeId)

      if (run?.streaming || (run && run.pendingPermissionRequestIds.size > 0)) {
        pendingApiRuntimeRefreshRef.current = true
        toast.warning(
          "API 配置已保存；当前请求结束后会刷新运行会话，当前会话上下文会保留"
        )
        return
      }

      pendingApiRuntimeRefreshRef.current = false
      pendingComposerRuntimeRefreshRef.current = false
      const sid = run?.jsonlSessionId ?? (run ? findInitSessionId(run.state) : null)
      if (sid) {
        setSelectedSessionId((cur) => {
          const next = cur ?? sid
          selectedSessionIdRef.current = next
          return next
        })
      }
      void closeRunningSession(runtimeId, {
        preserveConversationState: true
      })
        .then(() => toast.info(message))
        .catch((error) => {
          toast.error(`刷新 API 会话失败: ${String(error)}`)
        })
    },
    [closeRunningSession]
  )

  const refreshActiveComposerRuntime = useCallback(
    (message = "会话启动配置已刷新，下一次发送会使用新配置"): void => {
      const runtimeId = activeRuntimeIdRef.current ?? sessionIdRef.current
      if (!runtimeId) {
        pendingComposerRuntimeRefreshRef.current = false
        return
      }
      const run = runningSessionsRef.current.get(runtimeId)
      if (run && run.apiLaunchProfileKey !== currentApiLaunchProfileKey()) {
        // New-provider selections must never patch the captured old process.
        pendingApiRuntimeRefreshRef.current = true
        return
      }
      if (run?.configurationUpdate || run?.streaming || run?.pendingPermissionRequestIds.size) {
        pendingComposerRuntimeRefreshRef.current = true
        return
      }

      pendingApiRuntimeRefreshRef.current = false
      pendingComposerRuntimeRefreshRef.current = false
      if (run && run.permissionMode === run.launchPermissionMode && sameComposerPrefs(run.composerPrefs, run.launchComposerPrefs)) return
      const profile = loadThirdPartyApiConfig()
      const patch = run && hotRuntimePatch(run, profile.enabled && profile.inputFormat === "openai-chat-completions")
      if (run && patch) {
        const modelChanged = run.composerPrefs.model !== run.launchComposerPrefs.model
        const selected = cloneComposerPrefs(run.composerPrefs)
        const work = (async () => {
          await coordinatorRef.current.waitForSettlement(run.owner.key)
          if (runningSessionsRef.current.get(runtimeId) !== run
            || run.apiLaunchProfileKey !== currentApiLaunchProfileKey()
            || run.permissionMode !== run.launchPermissionMode
            || !sameComposerPrefs(run.composerPrefs, selected)) return
          const observed = modelChanged
            ? await applySessionRuntimeSettings(runtimeId, patch, selected.model || "default")
            : await applySessionRuntimeSettings(runtimeId, patch)
          if (runningSessionsRef.current.get(runtimeId) !== run) return
          confirmSelection(run, selected, observed)
          setRunningTick((tick) => tick + 1)
        })()
        const update = work.catch(async (error) => {
          // apply may have succeeded before confirmation failed. Retire this
          // captured process so an unconfirmed config cannot be reused.
          await closeRunningSession(runtimeId, { preserveConversationState: true })
          toast.error(`更新会话配置未确认，已关闭原进程；下一次发送将重新连接: ${String(error)}`)
          throw error
        })
        run.configurationUpdate = update
        void update.catch(() => {}).finally(() => {
          if (run.configurationUpdate !== update) return
          run.configurationUpdate = null
          setRunningTick((tick) => tick + 1)
          if (runningSessionsRef.current.get(runtimeId) !== run || activeRuntimeIdRef.current !== runtimeId
            || run.apiLaunchProfileKey !== currentApiLaunchProfileKey()) return
          if (pendingComposerRuntimeRefreshRef.current || !sameComposerPrefs(run.composerPrefs, run.launchComposerPrefs)) {
            refreshActiveComposerRuntime(message)
          } else if (modelChanged || patch.modelSettings) {
            refreshContextSummaryRef.current()
          }
        })
        setRunningTick((tick) => tick + 1)
        return
      }
      const sid = run?.jsonlSessionId ?? (run ? findInitSessionId(run.state) : null)
      if (sid) {
        setSelectedSessionId((cur) => {
          const next = cur ?? sid
          selectedSessionIdRef.current = next
          return next
        })
      }
      void closeRunningSession(runtimeId, { preserveConversationState: true })
        .then(() => toast.info(message))
        .catch((error) => {
          toast.error(`刷新会话启动配置失败: ${String(error)}`)
        })
    },
    [closeRunningSession]
  )

  const writeCurrentPermissionModeSidecar = useCallback(
    (mode: AppSettings["defaultPermissionMode"] | null) => {
      const activeRuntimeId = activeRuntimeIdRef.current
      const run = activeRuntimeId
        ? runningSessionsRef.current.get(activeRuntimeId)
        : null
      const cwd = run?.project.cwd ?? project?.cwd
      const sid =
        run?.jsonlSessionId ??
        (run ? findInitSessionId(run.state) : null) ??
        selectedSessionId ??
        findInitSessionId(stateRef.current)
      if (!cwd || !sid) return

      patchSessionSidecar(cwd, sid, { permissionMode: mode })
        .catch((e) => console.warn("sidecar permission mode write failed:", e))
    },
    [project?.cwd, selectedSessionId]
  )

  const ensureSidecarApiProfile = useCallback(
    async (
      p: Project,
      sid: string,
      apiProfileKey: string,
      apiLaunchProfileKey: string
    ): Promise<void> => {
      const existing = await readSessionSidecar(p.cwd, sid)
      const base = (
        existing && typeof existing === "object" && !Array.isArray(existing)
          ? existing
          : {}
      ) as Record<string, unknown>
      const storedProfileKey = sidecarApiProfileKey(base)
      const profileKey = storedProfileKey ?? apiProfileKey
      const hasConnectionProfile =
        typeof base.apiConnectionProfileKey === "string" &&
        base.apiConnectionProfileKey.trim()
      const hasLegacyProfile =
        typeof base.apiProfileKey === "string" && base.apiProfileKey.trim()
      const hasLaunchProfile =
        typeof base.apiLaunchProfileKey === "string" &&
        base.apiLaunchProfileKey.trim()
      const defaults: Record<string, unknown> = {}
      if (!hasConnectionProfile) defaults.apiConnectionProfileKey = profileKey
      if (!hasLegacyProfile) defaults.apiProfileKey = profileKey
      if (!hasLaunchProfile && !storedProfileKey) {
        defaults.apiLaunchProfileKey = apiLaunchProfileKey
      }
      if (Object.keys(defaults).length > 0) {
        await patchSessionSidecar(p.cwd, sid, {}, defaults)
      }
    },
    []
  )

  useEffect(() => {
    let stale = false
    void loadGlobalDefault(project?.cwd).then((defaults) => {
      if (stale) return
      setGlobalDefault(defaults)
      if (!sessionComposerRef.current) setComposerPrefs(currentComposerDefault(defaults))
    }).catch((error) => console.warn("读取项目模型默认配置失败:", error))
    return () => { stale = true }
  }, [project?.cwd])
  // Keep rapid picker/command changes in issue order, even if disk I/O finishes out of order.
  const composerWriteRef = useRef(Promise.resolve())
  const saveComposerSelection = useCallback((cwd: string, sid: string, composer: ComposerPrefs) => {
    composerWriteRef.current = composerWriteRef.current
      .then(() => patchSessionSidecar(cwd, sid, { composer }))
      .catch((error) => { toast.error(`未能保存会话模型设置：${String(error)}`) })
  }, [])

  const refreshContextSummary = useCallback(async () => {
    const runtimeId = activeRuntimeIdRef.current
    const run = runtimeId ? runningSessionsRef.current.get(runtimeId) : undefined
    if (!run || run.streaming || run.contextLoading || run.configurationUpdate || run.pendingPermissionRequestIds.size || run.capabilities?.contextUsageSummary !== "supported") return
    const generation = ++run.contextGeneration
    const conversationKey = viewOwnerRef.current.key
    run.contextLoading = true; run.contextError = null; setRunningTick((tick) => tick + 1)
    try {
      const result = await getSessionContextUsage(run.runtimeId)
      if (runningSessionsRef.current.get(run.runtimeId) !== run || run.contextGeneration !== generation || viewOwnerRef.current.key !== conversationKey) return
      run.contextSummary = normalizeContextUsageSummary(result, { contextWindowKnown: run.apiProfileKey === "official" && !!result.model && /^claude-[^\s]+$/.test(result.model) })
    } catch (error) {
      if (runningSessionsRef.current.get(run.runtimeId) === run && run.contextGeneration === generation) run.contextError = String(error)
    } finally {
      if (run.contextGeneration === generation) run.contextLoading = false
      setRunningTick((tick) => tick + 1)
    }
  }, [])
  refreshContextSummaryRef.current = () => { void refreshContextSummary() }

  const handleModelEffortChange = useCallback((next: Partial<ComposerPrefs>) => {
    const runtimeId = activeRuntimeIdRef.current
    const captured = runtimeId ? runningSessionsRef.current.get(runtimeId) : undefined
    const run = captured?.apiLaunchProfileKey === currentApiLaunchProfileKey() ? captured : undefined
    const intent = currentUiIntentRef.current
    const updated = patchComposerPrefs(intent.composerPrefs, next, currentComposerDefault(globalDefault),
      run?.canonicalModels, run?.modelCatalog?.capabilities)
    if (sameComposerPrefs(intent.composerPrefs, updated)) return

    intent.composerPrefs = updated
    sessionComposerRef.current = updated
    setComposerPrefs(updated)
    setSessionComposer(updated)
    if (run) run.sessionComposer = run.composerPrefs = updated
    const owner = run?.owner ?? ownersRef.current.get(intent.key)
    if (owner) owner.sessionComposer = owner.composerPrefs = updated
    const sid = selectedSessionIdRef.current ?? run?.jsonlSessionId ?? findInitSessionId(stateRef.current)
    if (project && sid) saveComposerSelection(project.cwd, sid, updated)
    refreshActiveComposerRuntime("已更新，下次发送生效")
  }, [project, refreshActiveComposerRuntime, globalDefault, saveComposerSelection])

  return {
    refreshActiveApiRuntime, refreshActiveComposerRuntime, writeCurrentPermissionModeSidecar,
    ensureSidecarApiProfile, saveComposerSelection, refreshContextSummary, handleModelEffortChange
  }
}

import { isActiveInput } from "@/lib/submissionCoordinator"
import { computerUse } from "@/lib/computerUse"
import { useEffect, useCallback } from "react"
import { toast } from "sonner"
import { stopSession, interruptSession } from "@/lib/ipc"
import type { Project } from "@/lib/projects"
import type { RunningSession } from "@/session/types"
import type { SessionState } from "@/session/useSessionState"
import type { SessionAccess } from "@/session/useSessionAccess"
import type { SessionReview } from "@/session/useSessionReview"
import type { SessionFeedback } from "@/session/useSessionFeedback"

/** 软中断兜底：interrupt 发出后超过该时长仍在 streaming，则强杀会话进程。 */
const INTERRUPT_FALLBACK_MS = 6_000

export type SessionLifecycle = ReturnType<typeof useSessionLifecycle>

export function useSessionLifecycle(session: SessionState, access: SessionAccess, review: SessionReview, feedback: SessionFeedback) {
  const {
    dispatch, setSessionId, setStreaming, setComposerPrefs, setSessionComposer, setRunningTick,
    setReviewDiffs, setPermissionRequests, stateRef, sessionIdRef, activeRuntimeIdRef,
    runningSessionsRef, sessionComposerRef, collabMcpEnabledRef, switchTokenRef,
    permissionReceiptsRef, checkpointControllerRef, checkpointBranchPreparingRef, viewOwnerRef,
    coordinatorRef, pruneClosedConversationOwners, applyPermissionModeState, flushRunningActions,
    applyRunningAction
  } = session
  const { settleInputAction, settleClaudeWorkspaceTrust } = access
  const { discardRunReview } = review
  const { networkToastTimestampsRef } = feedback

  /**
   * 清理软中断状态：取消强杀兜底定时器并复位 interrupting 标志。
   * 调用点：result 事件到达、stdin 写入失败回退强杀、closeRunningSession。
   */
  const clearInterruptState = useCallback((run: RunningSession) => {
    if (run.interruptTimer !== null) {
      window.clearTimeout(run.interruptTimer)
      run.interruptTimer = null
    }
    if (run.interrupting) {
      run.interrupting = false
      setRunningTick((tick) => tick + 1)
    }
  }, [])

  const closeRunningSession = useCallback(
    async (
      runtimeId: string,
      opts: {
        stopProcess?: boolean
        preserveConversationState?: boolean
      } = {}
    ) => {
      const run = runningSessionsRef.current.get(runtimeId)
      permissionReceiptsRef.current.forgetRuntime(runtimeId)
      computerUse.invalidateRuntime(runtimeId, true)
      if (!run) {
        setPermissionRequests((cur) =>
          cur.filter((request) => request.session_id !== runtimeId)
        )
        if (activeRuntimeIdRef.current === runtimeId) {
          activeRuntimeIdRef.current = null
          sessionIdRef.current = null
          setSessionId(null)
          setStreaming(false)
          if (!opts.preserveConversationState) setReviewDiffs([])
          collabMcpEnabledRef.current = false
        }
        if (opts.stopProcess !== false) {
          await stopSession(runtimeId).catch((e) => console.error(e))
        }
        return
      }

      if (!checkpointBranchPreparingRef.current && checkpointControllerRef.current?.getSnapshot().target?.runtimeId === runtimeId) checkpointControllerRef.current.invalidate("原会话进程已关闭，请重新预览")
      run.suggestionTracker.dismiss()
      const isActive = activeRuntimeIdRef.current === runtimeId
      // 关闭即强杀：清掉软中断兜底定时器，避免定时器在 run 移除后再触发误杀
      clearInterruptState(run)
      flushRunningActions(run)
      applyRunningAction(run, { kind: "runtime_exited" })
      run.publication?.cancel()
      run.unlisten.forEach((unlisten) => unlisten())
      run.unlisten = []
      // Retire synchronously before review cleanup yields. Queued old event
      // callbacks and permission frames must no longer find an owned runtime.
      if (run.owner.runtimeId === runtimeId) run.owner.runtimeId = null
      runningSessionsRef.current.delete(runtimeId)
      pruneClosedConversationOwners()
      networkToastTimestampsRef.current.delete(runtimeId)
      setPermissionRequests((cur) =>
        cur.filter((request) => request.session_id !== runtimeId)
      )
      if (isActive) {
        activeRuntimeIdRef.current = null
        sessionIdRef.current = null
        setSessionId(null)
        setStreaming(false)
        if (!opts.preserveConversationState) setReviewDiffs([])
        collabMcpEnabledRef.current = false
      }
      setRunningTick((tick) => tick + 1)
      // Start process termination immediately; review cancellation can await
      // descendants and must not leave the old writer alive in that interval.
      const stopping = opts.stopProcess !== false ? stopSession(runtimeId).catch((e) => console.error(e)) : Promise.resolve()
      await Promise.all([discardRunReview(run, true, true), stopping])
      setRunningTick((tick) => tick + 1)
    },
    [applyRunningAction, clearInterruptState, discardRunReview, flushRunningActions, pruneClosedConversationOwners]
  )

  const detachActiveSession = useCallback(async () => {
    checkpointControllerRef.current?.invalidate("正在切换对话，请重新预览")
    const runtimeId = activeRuntimeIdRef.current
    const run = runtimeId ? runningSessionsRef.current.get(runtimeId) : undefined
    if (run) flushRunningActions(run)
    activeRuntimeIdRef.current = null
    sessionIdRef.current = null
    setSessionId(null)
    setStreaming(false)
    setReviewDiffs([])
    collabMcpEnabledRef.current = false
    if (!runtimeId) return
    if (
      run &&
      !run.streaming &&
      ![...coordinatorRef.current.tasks.values()].some((task) => task.conversationKey === run.owner.key && isActiveInput(task)) &&
      run.pendingPermissionRequestIds.size === 0
    ) {
      void closeRunningSession(runtimeId)
    }
  }, [closeRunningSession, flushRunningActions])

  const stopActiveSession = useCallback(async () => {
    const runtimeId = activeRuntimeIdRef.current ?? sessionIdRef.current
    if (runtimeId) {
      await closeRunningSession(runtimeId)
      return
    }
    activeRuntimeIdRef.current = null
    sessionIdRef.current = null
    setSessionId(null)
    setStreaming(false)
    collabMcpEnabledRef.current = false
  }, [closeRunningSession])

  const findRunningSession = useCallback(
    (p: Project, jsonlSessionId: string): RunningSession | null => {
      for (const run of runningSessionsRef.current.values()) {
        if (run.project.id !== p.id) continue
        const sid = run.jsonlSessionId
        if (sid === jsonlSessionId) return run
      }
      return null
    },
    []
  )

  const stopRunningSessionForJsonl = useCallback(
    async (p: Project, jsonlSessionId: string) => {
      const targets: string[] = []
      for (const run of runningSessionsRef.current.values()) {
        if (run.project.id !== p.id) continue
        const sid = run.jsonlSessionId
        if (sid === jsonlSessionId) targets.push(run.runtimeId)
      }
      await Promise.all(targets.map((runtimeId) => closeRunningSession(runtimeId)))
    },
    [closeRunningSession]
  )

  const stopRunningSessionsForProject = useCallback(
    async (projectId: string) => {
      const targets = Array.from(runningSessionsRef.current.values())
        .filter((run) => run.project.id === projectId)
        .map((run) => run.runtimeId)
      await Promise.all(targets.map((runtimeId) => closeRunningSession(runtimeId)))
    },
    [closeRunningSession]
  )

  const activateRunningSession = useCallback((run: RunningSession) => {
    flushRunningActions(run)
    viewOwnerRef.current = { token: switchTokenRef.current, projectId: run.project.id, key: run.owner.key }
    activeRuntimeIdRef.current = run.runtimeId
    sessionIdRef.current = run.runtimeId
    setSessionId(run.runtimeId)
    setStreaming(run.streaming)
    dispatch({ kind: "replace_state", state: run.state })
    stateRef.current = run.state
    sessionComposerRef.current = run.sessionComposer
    setSessionComposer(run.sessionComposer)
    setComposerPrefs(run.composerPrefs)
    applyPermissionModeState(run.permissionMode, run.permissionModeSource)
    collabMcpEnabledRef.current = run.collabMcpEnabled
    setReviewDiffs(run.reviewDiffs)
  }, [applyPermissionModeState, flushRunningActions])

  const stop = useCallback(async () => {
    const runtimeId = activeRuntimeIdRef.current ?? sessionIdRef.current
    const run = runtimeId ? runningSessionsRef.current.get(runtimeId) : null
    if (run?.interrupting) return
    const coordinator = coordinatorRef.current
    const { writing, pendingGuide } = coordinator.stop(viewOwnerRef.current.key)
    settleInputAction(false)
    settleClaudeWorkspaceTrust(false)
    if (runtimeId) computerUse.invalidateRuntime(runtimeId)
    if (!run || !run.streaming) {
      // 非 streaming（或 run 不存在）：维持原有强杀语义
      await stopActiveSession()
      return
    }
    // Stop must not overtake a write that has not yet reached the CLI queue.
    if (writing) {
      await closeRunningSession(run.runtimeId, { preserveConversationState: true })
      return
    }
    run.interrupting = true
    run.upstreamStatus = null
    // 超时只能关闭发起中断的进程，期间用户可能切换了会话。
    const timer = window.setTimeout(() => {
      run.interruptTimer = null
      run.interrupting = false
      setRunningTick((tick) => tick + 1)
      if (!run.streaming) return
      toast.error("中断超时，已强制停止会话进程")
      void closeRunningSession(run.runtimeId, { preserveConversationState: true })
    }, INTERRUPT_FALLBACK_MS)
    run.interruptTimer = timer
    setRunningTick((tick) => tick + 1)
    try {
      const outcome = await interruptSession(run.runtimeId, pendingGuide)
      if (runningSessionsRef.current.get(run.runtimeId) !== run) return
      if (outcome.status === "stopped") {
        await closeRunningSession(run.runtimeId, { stopProcess: false, preserveConversationState: true })
        return
      }
      // A result can precede the receipt. Only the named attempts may change.
      coordinator.confirmCancelledGuides(run.owner.key, outcome.cancelled)
      for (const id of outcome.cancelled) run.streamMetrics.discard(id)
    } catch (error) {
      if (run.interruptTimer !== timer) return
      toast.error("中断未确认，已停止会话进程", { description: String(error) })
      await closeRunningSession(run.runtimeId, { preserveConversationState: true })
    }
  }, [
    stopActiveSession,
    settleInputAction,
    settleClaudeWorkspaceTrust,
    closeRunningSession
  ])

  useEffect(() => () => {
    for (const run of runningSessionsRef.current.values()) {
      run.publication?.cancel()
      run.unlisten.forEach((u) => u())
      stopSession(run.runtimeId).catch((e) => console.error(e))
    }
    runningSessionsRef.current.clear()
  }, [])

  return {
    clearInterruptState, closeRunningSession, detachActiveSession, findRunningSession,
    stopRunningSessionForJsonl, stopRunningSessionsForProject, activateRunningSession, stop
  }
}

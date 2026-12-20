import type { UnlistenFn } from "@tauri-apps/api/event"
import { isAwaitingDefinitiveResult } from "@/lib/submissionCoordinator"
import { inputMetadataPatch } from "@/lib/inputMetadata"
import { isTaskNotificationEvent, markAuthoredEvent } from "@/lib/messageOrigin"
import {
  GUIDE_READ_UNCONFIRMED, eventInputIds, guideResultOutcome, isBackgroundBatchReceipt,
  normalizeGuideHandoff, subagentResultInputIds
} from "@/lib/submission"
import { toast } from "sonner"
import {
  getSessionRuntimeSettings, listenSessionEvents, listenSessionLifecycle,
  listenSessionErrors, listenSessionProxyStatus, patchSessionSidecar
} from "@/lib/ipc"
import { crossesWrittenInputBoundary } from "@/lib/runReviewLifecycle"
import { parseCompactBoundary } from "@/lib/agentFeatures"
import { stampReviewResult } from "@/lib/reviewDiffs"
import { proxyStatusErrorText, reduceProxyStatus, shouldTrackProxyStatus } from "@/lib/proxyStatus"
import {
  commandSelectionAccepted, composerPrefsPatchFromCommandEvent, patchComposerPrefs,
  type ComposerPrefs
} from "@/lib/composerPrefs"
import { saveMcpStatusCache } from "@/lib/mcp"
import { saveSlashCommandsCache } from "@/lib/slashCommands"
import { planUsage } from "@/lib/planUsage"
import { markInterruptedResult } from "@/lib/reducer"
import { reduceSubagentRegistry, isForwardedSubagentEvent, type SubagentTransition } from "@/lib/subagents"
import type { ClaudeEvent } from "@/types/events"
import { emitSettingsBus } from "@/lib/settingsBus"
import { sidebarSessionKey } from "@/lib/sidebarActivity"
import type { RunningSession } from "@/session/types"
import {
  eventWithLaunchModelIntent, currentApiLaunchProfileKey, nullableComposerPrefs, sameComposerPrefs,
  recordRuntimeSettings, applyFastModeReport, confirmSelection
} from "@/session/runtimeSettings"
import { latestSessionInit } from "@/session/sessionSelectors"
import type { SessionState } from "@/session/useSessionState"
import type { SessionAccess } from "@/session/useSessionAccess"
import type { SessionReview } from "@/session/useSessionReview"
import type { SessionFeedback } from "@/session/useSessionFeedback"
import type { SessionLifecycle } from "@/session/useSessionLifecycle"
import type { SessionPreferences } from "@/session/useSessionPreferences"

export type SessionServices = {
  session: SessionState
  lifecycle: SessionLifecycle
  review: SessionReview
  access: SessionAccess
  preferences: SessionPreferences
  feedback: SessionFeedback
}

export async function listenToSession(run: RunningSession, services: SessionServices) {
  const { owner, runtimeId: id } = run
  const {
    setSelectedSessionId, setComposerPrefs, globalDefault, effortLevels, setSessionComposer,
    setSidebarRefreshKey, setRunningTick, selectedSessionIdRef, activeRuntimeIdRef,
    runningSessionsRef, sentInputsRef, sessionComposerRef, coordinatorRef,
    pendingApiRuntimeRefreshRef, pendingComposerRuntimeRefreshRef, refreshContextSummaryRef,
    applyRunningAction, syncRunningSessionStreaming, setRunningSessionTurnActive
  } = services.session
  const { clearInterruptState, closeRunningSession } = services.lifecycle
  const { finishRunReview } = services.review
  const { settlePermissionRequest } = services.access
  const {
    refreshActiveApiRuntime, refreshActiveComposerRuntime, ensureSidecarApiProfile,
    saveComposerSelection
  } = services.preferences
  const { reportNetworkError, noteCompletion, maybeGenerateSessionTitle } = services.feedback

  let commandChange: { patch: Partial<ComposerPrefs>; inputId?: string } | null = null
  const syncCommandSelection = async (patch: Partial<ComposerPrefs>) => {
    const previous = run.launchComposerPrefs
    const observed = run.capabilities?.runtimeSettingsControl === "supported" ? await getSessionRuntimeSettings(id) : undefined
    if (runningSessionsRef.current.get(id) !== run || run.launchComposerPrefs !== previous) return
    const actual = { ...observed?.applied, fastModeState: observed?.fastModeState ?? run.actualConfig.fastModeState }
    if ((observed || patch.fastMode !== undefined)
      && !commandSelectionAccepted(patch, actual, run.actualConfig.model, run.canonicalModels)) {
      if (observed) recordRuntimeSettings(run, observed, previous.model)
      return
    }
    // /model keeps an explicit CLI effort override, unlike selecting a model in the picker.
    const changes = patch.model === undefined ? patch : { ...patch, effort: previous.effort }
    const selected = patchComposerPrefs(previous, changes, globalDefault, run.canonicalModels)
    confirmSelection(run, selected, observed)
    if (!sameComposerPrefs(previous, run.composerPrefs)
      || (activeRuntimeIdRef.current === id && run.apiLaunchProfileKey !== currentApiLaunchProfileKey())) return
    run.composerPrefs = owner.composerPrefs = selected
    run.sessionComposer = owner.sessionComposer = nullableComposerPrefs(selected)
    if (activeRuntimeIdRef.current === id) {
      sessionComposerRef.current = run.sessionComposer
      setSessionComposer(run.sessionComposer)
      setComposerPrefs(selected)
    }
    if (run.jsonlSessionId) saveComposerSelection(run.project.cwd, run.jsonlSessionId, selected)
  }
  function settleResult(event: Record<string, unknown>, subagentTransition: SubagentTransition) {
    // Set the file boundary synchronously before exposing an idle turn.
    const intermediate = subagentTransition.resultDisposition === "intermediate"
    const written = [...coordinatorRef.current.tasks.values()].filter((task) => task.conversationKey === owner.key
      && isAwaitingDefinitiveResult(task))
    const resultIds = subagentResultInputIds(run.deferredResultIds, event, written, intermediate)
    const guideOutcome = guideResultOutcome(event, written.filter((task) => task.mode === "guide" && task.runState === "running" && !resultIds?.includes(task.attemptId))
      .map((task) => ({ id: task.messageId, attemptId: task.attemptId, received: task.deliveryState === "acknowledged" })))
    const continuingGuide = guideOutcome.continued.length > 0
    const crossedGuide = crossesWrittenInputBoundary(written, resultIds)
    coordinatorRef.current.unconfirmed(owner.key, guideOutcome.unconfirmed, GUIDE_READ_UNCONFIRMED)
    if (!intermediate && crossedGuide && !continuingGuide) run.reviewUnreliableReason = resultIds?.length === 0
      ? "CLI 结果输入关联无效，本轮文件边界无法可靠归属"
      : "仍有已写入引导或输入未被本次结果确认，文件边界无法单独归属本轮"
    const reviewBoundary = intermediate || continuingGuide ? undefined
      : run.reviewUnreliableReason ? run.reviewLifecycle?.rejectBoundary(run.reviewUnreliableReason) : finishRunReview(run)
    const activeAttemptId = run.activeInputId ? coordinatorRef.current.tasks.get(run.activeInputId)?.attemptId : undefined
    const completedAttemptId = activeAttemptId && (!resultIds || resultIds.includes(activeAttemptId)) ? activeAttemptId : resultIds?.[0]
    if (!intermediate && completedAttemptId === activeAttemptId) run.activeInputId = null
    // 软中断在此收尾：result 到达即回合已终止，清掉 interrupting 态与强杀兜底定时器
    clearInterruptState(run)
    // 把网络相关的失败 result 也走一遍 toast；主要看 result/error 文本。
    const isError = event.is_error === true
    const interrupted = event.terminal_reason === "interrupted"
    if (isError && !interrupted) {
      const text = [event.result, event.error, event.stop_reason]
        .filter((v): v is string => typeof v === "string")
        .join("\n")
      if (text) {
        reportNetworkError(run.runtimeId, "result", text)
      }
    }
    const resultSessionId = typeof event.session_id === "string" ? event.session_id : run.jsonlSessionId
    // 回合结束：上游状态条不再有意义（成功则已 recovered，失败则 result 错误已落地）
    run.upstreamStatus = null
    run.phase = { kind: intermediate ? "background" : "completed", since: Date.now() }
    setRunningSessionTurnActive(run, false)
    setRunningTick((tick) => tick + 1)
    run.compacting = false
    if (intermediate) {
      // 前台 turn 已结束，但异步 Agent 尚未全部完成并被主会话汇总。
      // reducer 不插入“完成”卡；整体 streaming 由 subagent cycle 保持。
      setSidebarRefreshKey((k) => k + 1)
      return
    }
    if (!continuingGuide && completedAttemptId && resultSessionId) run.suggestionTracker.completeTurn(completedAttemptId, resultSessionId, !isError && !interrupted)
    coordinatorRef.current.complete(owner.key, isError || interrupted, resultIds, () => reviewBoundary ?? Promise.resolve())
    if (!continuingGuide && !interrupted && !isError && resultSessionId) maybeGenerateSessionTitle(run, resultSessionId)
    // A guide sent at the boundary may already be waiting in the CLI for
    // the next turn. Keep it active; this result must not settle that input.
    const stillRunning = coordinatorRef.current.hasRunning(owner.key)
    if (!interrupted && !stillRunning) noteCompletion(sidebarSessionKey(run.project.id, resultSessionId ?? owner.key), run.project.name, isError, event.result)
    if (stillRunning) {
      run.phase = continuingGuide
        ? { kind: "guiding", since: Date.now() }
        : { kind: "starting", since: Date.now(), detail: "仍有已写入输入等待 CLI 后续回合确认" }
    } else {
      run.reviewUnreliableReason = null
    }
    setRunningSessionTurnActive(run, stillRunning)
    // Query only after settlement: a queued guide may already own the next turn.
    if (!stillRunning && activeRuntimeIdRef.current === run.runtimeId) refreshContextSummaryRef.current()
    setSidebarRefreshKey((k) => k + 1)
    if (resultSessionId) {
      // Backend merges this patch under a per-session lock. Composer is a
      // default only: a concurrent explicit picker update must win.
      const patch: Record<string, unknown> = {
        ...inputMetadataPatch(run.state),
        result: event,
        apiProfileKey: run.apiProfileKey,
        apiConnectionProfileKey: run.apiProfileKey,
        apiLaunchProfileKey: run.apiLaunchProfileKey
      }
      if (run.permissionModeSource === "session") {
        patch.permissionMode = run.permissionMode
      }
      patchSessionSidecar(
        run.project.cwd,
        resultSessionId,
        patch,
        run.sessionComposer ? { composer: run.sessionComposer } : undefined
      )
        .then(() => {
          setSidebarRefreshKey((k) => k + 1)
          emitSettingsBus("usage")
        })
        .catch((e) => console.warn("sidecar write failed:", e))
    }
    if (activeRuntimeIdRef.current !== run.runtimeId) return
    if (pendingApiRuntimeRefreshRef.current) refreshActiveApiRuntime()
    else if (pendingComposerRuntimeRefreshRef.current) refreshActiveComposerRuntime()
  }

  // Esc may close this runtime while Tauri is registering a listener.
  function register(unlisten: UnlistenFn) {
    if (runningSessionsRef.current.get(id) !== run) {
      unlisten()
      throw new DOMException("会话已关闭", "AbortError")
    }
    run.unlisten.push(unlisten)
  }

  register(await listenSessionEvents(id, (ev) => {
    if (runningSessionsRef.current.get(id) !== run) return
    if (isBackgroundBatchReceipt(ev)) return
    let event = stampReviewResult(markInterruptedResult(
      eventWithLaunchModelIntent(run, ev),
      run.interrupting && !isForwardedSubagentEvent(ev)
    ))
    if (event.type === "result" && event.is_error && run.capabilities?.immediateGuide === "supported" && !isForwardedSubagentEvent(event)) {
      event = normalizeGuideHandoff(event, [...coordinatorRef.current.tasks.values()].filter((task) => task.conversationKey === owner.key))
    }
    if (ev.type === "control_cancel_request") {
      const requestId = ev.request_id
      if (typeof requestId === "string") settlePermissionRequest(run.runtimeId, requestId)
      run.publication?.immediate()
      return
    }
    // Every API response carries both plan windows; no usage request needed.
    if (event.type === "rate_limit_event" && run.apiProfileKey === "official") {
      planUsage.acceptRateLimitInfo(event.rate_limit_info, run.planUsageEpoch)
    }
    if (event.type === "prompt_suggestion") {
      if (run.suggestionTracker.accept(event, run.suggestionTracker.owner)) setRunningTick((tick) => tick + 1)
      run.publication?.immediate()
      return
    }
    const acknowledgedId = event.type === "user" && typeof event.uuid === "string" ? event.uuid : undefined
    const localEcho = acknowledgedId && !isForwardedSubagentEvent(event)
      ? coordinatorRef.current.acknowledge(acknowledgedId) : false
    if (localEcho && !run.interrupting && coordinatorRef.current.hasRunning(owner.key)) setRunningSessionTurnActive(run, true)
    event = markAuthoredEvent(localEcho ? { ...event, claudinalAuthored: true } : event, run.state.entries)
    run.streamMetrics.observe(event)
    if (event.type === "system" && event.subtype === "init") event = { ...event, claudinalRuntimeId: run.runtimeId }
    const subagentTransition = reduceSubagentRegistry(run.subagents, event)
    if (subagentTransition.changed) {
      run.subagents = subagentTransition.registry
      syncRunningSessionStreaming(run)
    }
    applyRunningAction(run, { kind: "event", event, subagentTransition })
    if (isForwardedSubagentEvent(event)) return
    const t = event.type
    if ((t === "user" || t === "attachment") && isTaskNotificationEvent(event as Record<string, unknown>)) setRunningSessionTurnActive(run, true)
    if (t === "notification" || t === "system" || t === "result") {
      // Native fields only; do not infer Fast from preferences or message text.
      if (applyFastModeReport(run.actualConfig, ev as { fast_mode_state?: unknown; fast_mode_disabled_reason?: unknown })) setRunningTick((tick) => tick + 1)
    }
    if (t === "assistant" || t === "stream_event") {
      const responseIds = eventInputIds(event)
      coordinatorRef.current.response(owner.key, responseIds)
      if (responseIds?.length && !run.interrupting && coordinatorRef.current.hasRunning(owner.key)) setRunningSessionTurnActive(run, true)
    }
    const knownSessionId = "session_id" in event && typeof event.session_id === "string" ? event.session_id : undefined
    if (knownSessionId && run.jsonlSessionId !== knownSessionId) {
      run.jsonlSessionId = knownSessionId
      owner.sessionId = knownSessionId
      for (const receipt of sentInputsRef.current.values()) if (receipt.conversationKey === owner.key) receipt.sessionId = knownSessionId
      void patchSessionSidecar(run.project.cwd, knownSessionId, inputMetadataPatch(run.state)).catch(console.warn)
      void ensureSidecarApiProfile(
        run.project,
        knownSessionId,
        run.apiProfileKey,
        run.apiLaunchProfileKey
      ).catch((e) => console.warn("sidecar api profile write failed:", e))
      if (activeRuntimeIdRef.current === run.runtimeId) {
        setSelectedSessionId((cur) => {
          const next = cur ?? knownSessionId
          selectedSessionIdRef.current = next
          return next
        })
      }
      setRunningTick((tick) => tick + 1)
    }
    if (t === "user") {
      const patch = composerPrefsPatchFromCommandEvent(event, effortLevels.length ? effortLevels : undefined)
      if (patch) commandChange = { patch, inputId: acknowledgedId }
    }
    if (event.type === "result" && commandChange) {
      const { inputId, patch } = commandChange
      const ids = eventInputIds(event)
      if (!inputId || !ids || ids.includes(inputId)) {
        commandChange = null
        if (!event.is_error && event.terminal_reason !== "interrupted") {
          run.configurationUpdate = syncCommandSelection(patch).catch((error) => {
            toast.error(`读取命令后的会话配置失败：${String(error)}`)
          }).finally(() => {
            run.configurationUpdate = null
            if (runningSessionsRef.current.get(id) !== run) return
            setRunningTick((tick) => tick + 1)
            if (activeRuntimeIdRef.current !== id) return
            if (pendingComposerRuntimeRefreshRef.current) refreshActiveComposerRuntime()
            else refreshContextSummaryRef.current()
          })
        }
      }
    }
    if (
      t === "stream_event" &&
      (event as { event?: { type?: string } }).event?.type === "message_start"
    ) {
      setRunningSessionTurnActive(run, true)
    }
    if (event.type === "system") {
      const boundary = parseCompactBoundary(event)
      if (boundary && boundary.sessionId === run.jsonlSessionId) {
        run.compactBoundary = boundary; run.compacting = false
        run.contextGeneration++; run.contextSummary = null; run.contextLoading = false
        setRunningTick((tick) => tick + 1)
      }
      if (event.subtype === "status") {
        const compacting = event.status === "compacting"
        if (run.compacting !== compacting) {
          run.compacting = compacting
          setRunningTick((tick) => tick + 1)
        }
      }
      if (event.subtype === "init") {
        const init = ev as { model?: unknown; fast_mode_state?: unknown; fast_mode_disabled_reason?: unknown }
        if (typeof init.model === "string") {
          run.actualConfig.model = init.model
          if (/^claude-[^\s]+$/.test(init.model)) run.canonicalModels[run.launchComposerPrefs.model] = init.model
        }
        setRunningTick((tick) => tick + 1)
      }
      const apiKeySource = event.apiKeySource
      if (typeof apiKeySource === "string" && apiKeySource) {
        try {
          localStorage.setItem("claudinal.api-key-source", apiKeySource)
        } catch {
          // ignore
        }
      }
      if (event.subtype === "init" || event.subtype === "commands_changed") {
        const init = latestSessionInit(run.state)
        if (init) saveSlashCommandsCache(init.slashCommands, run.commandScope)
      }
      const mcpServers = event.mcp_servers
      if (Array.isArray(mcpServers)) {
        saveMcpStatusCache(
          mcpServers.filter(
            (server): server is { name: string; status: string } =>
              server &&
              typeof server === "object" &&
              typeof (server as { name?: unknown }).name === "string" &&
              typeof (server as { status?: unknown }).status === "string"
          )
        )
      }
    }
    if (event.type === "result") settleResult(event, subagentTransition)
  }))
  register(await listenSessionErrors(id, (line) => {
    if (runningSessionsRef.current.get(id) !== run) return
    const ev: ClaudeEvent = { type: "stderr", line }
    applyRunningAction(run, { kind: "event", event: ev })
    reportNetworkError(run.runtimeId, "stderr", line)
  }))
  register(await listenSessionProxyStatus(id, (ev) => {
    if (runningSessionsRef.current.get(id) !== run) return
    if (!shouldTrackProxyStatus(run.streaming, run.interrupting)) return
    run.upstreamStatus = reduceProxyStatus(run.upstreamStatus, ev, Date.now())
    setRunningTick((tick) => tick + 1)
    if (ev.kind === "upstream-error" || ev.kind === "network-error") {
      reportNetworkError(run.runtimeId, "proxy", proxyStatusErrorText(ev))
    }
  }))
  register(await listenSessionLifecycle(id, (event) => {
    if (runningSessionsRef.current.get(id) !== run) return
    coordinatorRef.current.connectionLost(owner.key)
    applyRunningAction(run, { kind: "runtime_exited" })
    if (run.turnActive && !run.interrupting) {
      applyRunningAction(run, { kind: "event", event: {
        type: "stderr", line: `CLI 连接已结束（退出码 ${event.exitCode ?? "未知"}），请检查记录后继续。`
      } as ClaudeEvent })
    }
    void closeRunningSession(id, { stopProcess: false, preserveConversationState: true })
  }))
}

import type { SubmittedInput, SubmissionAdapter } from "@/lib/submissionCoordinator"
import { retryInputFromTranscript } from "@/lib/retryInput"
import { computerUse } from "@/lib/computerUse"
import { compileUserInput, inputUiBlocks, validateInputSize } from "@/lib/compileUserInput"
import { parseCommand, routeCommand } from "@/lib/commandRegistry"
import { saveOutbox, removeOutbox, updateOutboxState } from "@/lib/outbox"
import { toast } from "sonner"
import { claudeWorkspaceTrustInfo, sendUserMessage, readSessionTranscript } from "@/lib/ipc"
import { loadCollabSettings } from "@/lib/collabSettings"
import { loadThirdPartyApiStore } from "@/lib/thirdPartyApi"
import { reduce } from "@/lib/reducer"
import { shouldPromptClaudeWorkspaceTrust } from "@/lib/claudeWorkspaceTrust"
import type { InputContext } from "@/session/types"
import {
  currentAuthorizationRevision, currentApiLaunchProfileKey, submissionTargetLabel,
  cloneComposerPrefs, sameComposerPrefs
} from "@/session/runtimeSettings"
import { latestSessionInit } from "@/session/sessionSelectors"
import type { SessionServices } from "@/session/listenToSession"
import type { useSessionLaunch } from "@/session/useSessionLaunch"

// The original input is restored by UUID sidecar metadata; literal markers are never stripped.
const COLLAB_PREFIX_TAG = "[Claudinal 协同模式]"
const COLLAB_PROMPT_SEPARATOR = "\n\n用户需求：\n"

function buildCollaborationPrompt(text: string, explicitSwarm: boolean) {
  const dispatch = explicitSwarm
    ? "本轮用户指定蜂群。先调用 swarm_status，再按流程建立蜂群并派发至少一个助手，等待并汇总结果。"
    : "简单问答可直接回答。其他任务先调用 swarm_status。只做调度时把规划与执行交给默认助手，普通模式下可自行处理单一模块的小任务。"
  return `${COLLAB_PREFIX_TAG} ${dispatch} 遵循 swarm_status 返回的本会话权限、可用助手和 workflowHint。同一任务追问优先复用原助手；相关任务用精炼结论和证据引用交接，避免重复读同一批文件。${COLLAB_PROMPT_SEPARATOR}${text}`
}

const SEND_STEP_WARN_MS = 1_000

async function measureSendStep<T>(
  label: string,
  task: () => Promise<T>,
  warnAfterMs = SEND_STEP_WARN_MS
): Promise<T> {
  const startedAt = performance.now()
  try {
    return await task()
  } finally {
    const elapsed = performance.now() - startedAt
    if (elapsed >= warnAfterMs) {
      console.warn(`[send] ${label} took ${Math.round(elapsed)}ms`)
    }
  }
}

export function createSubmissionAdapter(services: SessionServices, ensureSession: ReturnType<typeof useSessionLaunch>): SubmissionAdapter<InputContext> {
  const {
    dispatch, project, setRunningTick, stateRef, selectedSessionIdRef, runningSessionsRef,
    sentInputsRef, installedSkillCommandsRef, ownersRef, checkpointControllerRef, viewOwnerRef,
    currentUiIntentRef, coordinatorRef, pruneClosedConversationOwners, rememberSentInput,
    applyRunningAction, setRunningSessionTurnActive
  } = services.session
  const { beginRunReview, discardRunReview } = services.review
  const { ensureClaudeWorkspaceTrust } = services.access

  const updateSubmittedMessage = (task: SubmittedInput<InputContext>) => {
    const owner = task.context.owner
    const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
    const payload = task.payloadRef
    const currentState = run?.state ?? owner.state
    const existing = [...currentState.entries, ...(currentState.pendingInputs ?? [])].find((e) => e.kind === "message" && e.id === task.messageId)
    const uiBlocks = existing?.kind === "message" && existing.rawText === payload.text && existing.inputRevision === task.inputRevision && !existing.submissionPendingNames?.length
      ? existing.blocks : payload.uiBlocks ?? inputUiBlocks(payload.text, payload.images, payload.documents)
    const message = {
      kind: "message" as const, role: "user" as const, id: task.messageId, streaming: false,
      blocks: payload.pendingNames?.length ? [...uiBlocks, ...payload.pendingNames.map((name) => ({ type: "attachment" as const, attachmentName: name, attachmentContentMode: "metadata-only" as const }))] : uiBlocks,
      rawText: payload.text, ts: existing?.ts ?? task.createdAt, localState: task.localState, deliveryState: task.deliveryState,
      delivery: task.mode === "guide" ? "guide" as const : undefined,
      runState: task.runState, attemptId: task.attemptId, attemptIds: task.attempts.map((a) => a.id), attemptDetails: task.attempts.map((a) => ({ ...a })), inputRevision: task.inputRevision,
      transcriptUuid: existing?.kind === "message" && existing.attemptId === task.attemptId ? existing.transcriptUuid : undefined,
      submissionTimings: { registered: task.timings.registered, saved: task.timings.saved, writeStarted: task.timings.writeStarted, written: task.timings.written, firstResponse: task.timings.firstResponse },
      submissionError: task.error, submissionPendingNames: payload.pendingNames
    }
    const pending = task.queuedBehindTurn && task.timings.writeStarted === undefined
    if (run) {
      if (run.suggestionTurnId !== task.attemptId && task.timings.writeStarted === undefined) {
        run.suggestionTurnId = task.attemptId
        run.suggestionTracker.beginTurn(task.attemptId)
        run.contextGeneration++
        run.contextSummary = null; run.contextLoading = false
        checkpointControllerRef.current?.invalidate("已登记新输入，请在完成后重新预览")
      }
      const times = task.timings
      run.timings = Object.fromEntries(Object.entries(times).map(([key, value]) => [key, key === "registered" ? 0 : value === undefined ? undefined : Math.max(0, value - times.registered)]))
      applyRunningAction(run, { kind: "submitted_input", message, pending })
    }
    else {
      owner.state = reduce(owner.state, { kind: "submitted_input", message, pending })
      if (viewOwnerRef.current.key === owner.key) { stateRef.current = owner.state; dispatch({ kind: "replace_state", state: owner.state }) }
    }
    setRunningTick((tick) => tick + 1)
  }
  const persistSubmittedInput = (task: SubmittedInput<InputContext>) => saveOutbox({
    schemaVersion: 1, id: task.messageId, cwd: task.context.owner.project.cwd, conversationId: task.context.owner.sessionId,
    runtimeId: task.context.owner.runtimeId ?? undefined, text: task.payloadRef.text, images: task.payloadRef.images, documents: task.payloadRef.documents, attempts: task.attempts.map((a) => ({ ...a })), mode: task.mode, state: task.deliveryState,
    createdAt: task.createdAt, conversationKey: task.conversationKey, attemptId: task.attemptId,
    inputRevision: task.inputRevision, profileRevision: task.profileRevision
  })
  const checkInputTarget = (task: SubmittedInput<InputContext>) => {
    coordinatorRef.current.assertCurrent(task)
    if (currentAuthorizationRevision() !== task.context.authorizationRevision) throw new Error("授权配置已改变，请恢复原配置后重试")
    const owner = task.context.owner
    if (currentApiLaunchProfileKey(task.context.providerId) !== task.profileRevision) throw new Error("此提供商配置已改变，请按当前配置重试")
    if (!task.context.allowOriginalConfiguration && currentUiIntentRef.current.key === owner.key) {
      if (loadThirdPartyApiStore().activeProviderId !== task.context.providerId) throw new Error("提供商选择已改变，尚未发送；可按当前配置重试")
      if (task.context.permissionMode !== currentUiIntentRef.current.permissionMode || !sameComposerPrefs(task.context.composerPrefs, currentUiIntentRef.current.composerPrefs)) throw new Error("模型或权限已改变，尚未发送；可按当前配置重试")
    }
  }
  return {
    captureAttemptContext: (context) => ({
      providerId: context.providerId, target: submissionTargetLabel(context), cwd: context.owner.project.cwd,
      sessionId: context.owner.sessionId, composerPrefs: cloneComposerPrefs(context.composerPrefs),
      sessionComposer: context.sessionComposer ? cloneComposerPrefs(context.sessionComposer) : null,
      permissionMode: context.permissionMode, authorizationRevision: context.authorizationRevision,
      collaborationMode: context.collaborationMode, allowOriginalConfiguration: !!context.allowOriginalConfiguration,
      computerUseEnabled: context.computerUseEnabled,
      options: { mode: context.options.mode, bypassPreprocess: !!context.options.bypassPreprocess,
        skillName: context.options.skillInvocation?.name }
    }),
    changed: updateSubmittedMessage,
    persist: persistSubmittedInput,
    prepare: async (task) => {
      const { owner, options } = task.context
      checkInputTarget(task)
      let text = task.payloadRef.text
      const { images, documents } = task.payloadRef
      if (!options.bypassPreprocess) {
        const init = latestSessionInit(owner.state)
        const route = routeCommand(text, init?.slashCommands ?? (viewOwnerRef.current.key === owner.key ? installedSkillCommandsRef.current : []), init?.terminalSlashCommands)
        checkInputTarget(task)
        if (route === "terminal") throw new Error("此命令需要交互式终端，请在项目目录运行 Claude CLI；原文已保留，尚未发送")
        if (route === "unconfirmed_cli" && task.context.approvedCommand !== text) {
          task.context.approvedCommand = text
          toast.info("命令将原样交给 CLI", { description: "当前会话尚未列出该命令；部分 CLI 版本可能按普通模型请求处理并产生用量。" })
        }
        if (task.context.collaborationMode) {
          if (!loadCollabSettings().enabled) throw new Error("请先启用协同配置后重试")
          if (route === "swarm") text = parseCommand(text)!.arguments
          text = buildCollaborationPrompt(text, task.context.collaborationMode === "swarm")
        }
      }
      const trust = await claudeWorkspaceTrustInfo(owner.project.cwd)
      checkInputTarget(task)
      if (shouldPromptClaudeWorkspaceTrust(trust)) {
        coordinatorRef.current.status(task, "needs_confirmation")
        if (viewOwnerRef.current.key !== owner.key) throw new Error("请回到此对话确认工作区后重试")
        if (!(await ensureClaudeWorkspaceTrust())) { coordinatorRef.current.cancel(task.messageId); throw new DOMException("工作区未授权", "AbortError") }
      }
      checkInputTarget(task)
      coordinatorRef.current.status(task, "preparing")
      task.context.cliBlocks = options.cliBlocks ?? compileUserInput(text, images, documents)
      validateInputSize(task.context.cliBlocks)
      const id = await measureSendStep("ensureSession", () => ensureSession(owner, task))
      checkInputTarget(task)
      const run = id ? runningSessionsRef.current.get(id) : undefined
      if (!run) throw new Error("会话连接失败，尚未发送")
      if (task.context.collaborationMode && !run.collabMcpEnabled) throw new Error("此会话未加载协同 MCP，请新建会话")
      if (run.interrupting) throw new Error("正在停止，请结束后重试")
      if (run.streaming && (task.mode !== "guide" || run.capabilities?.midTurnInput !== "supported")) throw new Error("当前会话尚未确认支持引导，请本轮结束后发送")
      await coordinatorRef.current.waitForSettlement(owner.key)
      checkInputTarget(task)
      await measureSendStep("beginRunReview", () => beginRunReview(run))
      if (task.controller.signal.aborted) { await discardRunReview(run); coordinatorRef.current.assertCurrent(task) }
      checkInputTarget(task)
      if (shouldPromptClaudeWorkspaceTrust(await claudeWorkspaceTrustInfo(owner.project.cwd))) throw new Error("工作区授权已撤销，尚未发送")
      checkInputTarget(task)
      // Keep native recovery cancellable. No request has reached stdin yet.
      if (!run.streaming) await computerUse.resumeRuntime(run.runtimeId)
    },
    write: async (task) => {
      try { checkInputTarget(task) } catch (error) { throw Object.assign(new Error(String(error)), { deliveryCertainty: "not_sent" }) }
      const owner = task.context.owner
      const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
      if (!run) throw Object.assign(new Error("会话已结束"), { deliveryCertainty: "not_sent" })
      if (run.apiLaunchProfileKey !== task.profileRevision || run.launchPermissionMode !== task.context.permissionMode
        || !sameComposerPrefs(run.launchComposerPrefs, task.context.composerPrefs)) throw Object.assign(new Error("运行会话配置与本次尝试不一致，尚未发送"), { deliveryCertainty: "not_sent" })
      await run.configurationUpdate?.catch(() => {})
      // A result can arrive while prepare/persist is awaiting. Re-establish a
      // baseline after that result's review settles before writing the next turn.
      try {
        await coordinatorRef.current.waitForSettlement(owner.key)
        await beginRunReview(run)
        checkInputTarget(task)
        if (runningSessionsRef.current.get(run.runtimeId) !== run || run.launchPermissionMode !== task.context.permissionMode
          || !sameComposerPrefs(run.launchComposerPrefs, task.context.composerPrefs)) throw new Error("运行会话配置已变化，尚未发送")
        if (run.interrupting) throw new Error("正在停止，尚未发送")
      } catch (error) { throw Object.assign(new Error(String(error)), { deliveryCertainty: "not_sent" }) }
      const guiding = task.mode === "guide" && run.streaming
      if (guiding && run.capabilities?.midTurnInput !== "supported") throw Object.assign(new Error("当前会话不支持引导"), { deliveryCertainty: "not_sent" })
      const blocks = task.context.cliBlocks!
      rememberSentInput({ localId: task.messageId, attemptId: task.attemptId, cwd: owner.project.cwd,
        conversationKey: owner.key, sessionId: owner.sessionId, ts: task.createdAt })
      run.contextGeneration++; run.contextSummary = null; run.contextLoading = false
      checkpointControllerRef.current?.invalidate("新的回合已开始，请重新预览")
      if (/^\s*\/compact(?:\s|$)/.test(task.payloadRef.text)) run.compacting = true
      if (!guiding) { run.activeInputId = task.messageId; run.phase = { kind: "starting", since: Date.now() } }
      setRunningSessionTurnActive(run, true)
      try {
        run.streamMetrics.sent(task.attemptId, guiding)
        await sendUserMessage(run.runtimeId, blocks, task.attemptId, guiding ? "guide" : "followup")
      } catch (error) {
        if (task.deliveryState !== "acknowledged" && task.deliveryState !== "responded") {
          run.streamMetrics.discard(task.attemptId)
          if (guiding) throw error // Preserve the current run and its shared file baseline.
          run.activeInputId = null; setRunningSessionTurnActive(run, false)
          // Uncertain writes may have side effects; preserve and settle their baseline.
          if ((error as { deliveryCertainty?: string })?.deliveryCertainty === "not_sent") await discardRunReview(run)
          else await discardRunReview(run, true)
        }
        throw error
      }
    },
    settled: (task) => {
      if (task.deliveryState === "acknowledged" || task.deliveryState === "responded") void removeOutbox(task.messageId).catch(console.warn)
      else void updateOutboxState(task.messageId, task.deliveryState, task.attemptId).catch(console.warn)
    },
    archived: () => pruneClosedConversationOwners(),
    removed: (task) => {
      const owner = task.context.owner
      const run = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
      const action = { kind: "input_discarded" as const, messageId: task.messageId }
      if (run) applyRunningAction(run, action)
      else {
        owner.state = reduce(owner.state, action)
        if (viewOwnerRef.current.key === owner.key) { stateRef.current = owner.state; dispatch({ kind: "replace_state", state: owner.state }) }
      }
      void removeOutbox(task.messageId).catch((error) => toast.error(`删除本地恢复记录失败：${String(error)}`))
      setRunningTick((tick) => tick + 1)
      pruneClosedConversationOwners()
    },
    restorePayload: async (id) => {
      const receipt = sentInputsRef.current.get(id)
      const archive = coordinatorRef.current.archivedInputs.get(id)
      const owner = ownersRef.current.get(receipt?.conversationKey ?? archive?.conversationKey ?? "")
      const entry = (owner?.state ?? stateRef.current).entries.find((item) => item.kind === "message" && item.id === id)
      const sid = receipt?.sessionId ?? owner?.sessionId ?? selectedSessionIdRef.current
      const cwd = receipt?.cwd ?? owner?.project.cwd ?? project?.cwd
      if (!cwd || !sid || entry?.kind !== "message") return undefined
      const events = await readSessionTranscript(cwd, sid)
      return retryInputFromTranscript(events.find((event) => (event as { uuid?: string }).uuid === (entry.transcriptUuid ?? receipt?.attemptId ?? archive?.attemptId ?? id)), entry) ?? undefined
    }
  }
}

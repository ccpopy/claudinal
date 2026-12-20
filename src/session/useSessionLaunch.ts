import type { SubmittedInput } from "@/lib/submissionCoordinator"
import { computerUse } from "@/lib/computerUse"
import { useRef } from "react"
import {
  getSessionModels, getSessionRuntimeSettings, applySessionRuntimeSettings, spawnSession
} from "@/lib/ipc"
import { FramePublication } from "@/lib/framePublication"
import { PromptSuggestionTracker } from "@/lib/agentFeatures"
import { StreamMetrics } from "@/lib/streamMetrics"
import { buildProxyEnv, loadProxyAsync } from "@/lib/proxy"
import { loadSettings } from "@/lib/settings"
import { loadGlobalDefault, sessionModelCatalog } from "@/lib/composerPrefs"
import { enabledProviderList, loadCollabSettings, providerPathEnv, toCollabRuntimeSettings } from "@/lib/collabSettings"
import { saveSlashCommandsCache, slashCommandGeneration } from "@/lib/slashCommands"
import {
  buildClaudeLaunchEnv, loadThirdPartyApiConfigAsync, OFFICIAL_PROVIDER_ID,
  resolveThirdPartyComposerLaunchModel, resolveThirdPartyDefaultLaunchModel, trimApiUrl
} from "@/lib/thirdPartyApi"
import { planUsage } from "@/lib/planUsage"
import { settleSubagentRegistryForResume } from "@/lib/subagents"
import { titleModelCandidates } from "@/lib/sessionTitleGeneration"
import type { ConversationOwner, InputContext, RunningSession } from "@/session/types"
import {
  currentAuthorizationRevision, currentApiProfileKey, currentApiLaunchProfileKey,
  cloneComposerPrefs, sameComposerPrefs, recordRuntimeSettings, runtimeSettingsPatch
} from "@/session/runtimeSettings"
import { latestSessionInit, hasResumableConversationContext } from "@/session/sessionSelectors"
import { type SessionServices, listenToSession } from "@/session/listenToSession"

export function useSessionLaunch(services: SessionServices) {
  const {
    dispatch, setSessionId, setSelectedSessionId, setSelectedSessionMeta, setGlobalDefault,
    setRunningTick, setReviewDiffs, stateRef, sessionIdRef, selectedSessionIdRef, activeRuntimeIdRef,
    runningSessionsRef, collabMcpEnabledRef, switchTokenRef, viewOwnerRef, coordinatorRef,
    pendingForkRef
  } = services.session
  const { closeRunningSession } = services.lifecycle
  const { createRunReview } = services.review

  const startSession = async (owner: ConversationOwner, task: SubmittedInput<InputContext>): Promise<string | null> => {
    const project = owner.project
    let existing = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
    await existing?.configurationUpdate?.catch(() => {})
    existing = owner.runtimeId ? runningSessionsRef.current.get(owner.runtimeId) : undefined
    if (existing) {
      const matching = existing.apiLaunchProfileKey === task.profileRevision && existing.launchPermissionMode === task.context.permissionMode
        && sameComposerPrefs(existing.launchComposerPrefs, task.context.composerPrefs)
      if (matching) return existing.runtimeId
      if (existing.streaming || existing.pendingPermissionRequestIds.size) throw new Error("当前轮次仍使用原配置，请结束后按选定配置重试")
      await closeRunningSession(existing.runtimeId, { preserveConversationState: true })
    }
    const foreground = () => viewOwnerRef.current.key === owner.key
    const guard = () => {
      coordinatorRef.current.assertCurrent(task)
      if (currentAuthorizationRevision() !== task.context.authorizationRevision) throw new Error("授权配置已改变，请恢复原配置后重试")
      if (currentApiLaunchProfileKey(task.context.providerId) !== task.profileRevision) throw new Error("此提供商配置已改变，请按当前配置重试")
    }
    guard()
    let createdRuntimeId: string | null = null
    try {
      const [proxy, thirdPartyApi] = await Promise.all([loadProxyAsync(), loadThirdPartyApiConfigAsync(task.context.providerId)])
      const proxyEnv = buildProxyEnv(proxy)
      const cfg = loadSettings()
      const collabCfg = loadCollabSettings()
      const thirdPartyReady =
        thirdPartyApi.enabled &&
        !!trimApiUrl(thirdPartyApi.requestUrl) &&
        !!thirdPartyApi.apiKey.trim()
      if (task.context.providerId !== OFFICIAL_PROVIDER_ID && !thirdPartyReady) throw new Error("选定提供商的地址或密钥不可用，尚未发送")
      const thirdPartyEnv = thirdPartyReady
        ? buildClaudeLaunchEnv(thirdPartyApi)
        : {}
      const env = { ...thirdPartyEnv, ...proxyEnv }
      const apiProfileKey = currentApiProfileKey(task.context.providerId)
      const apiLaunchProfileKey = currentApiLaunchProfileKey(task.context.providerId)
      const fork = owner.fork
      let resumeSessionId = fork?.sourceId ?? owner.sessionId
      if (
        resumeSessionId &&
        !hasResumableConversationContext(owner.state.entries)
      ) {
        resumeSessionId = null
        owner.sessionId = null
        if (foreground()) { selectedSessionIdRef.current = null; setSelectedSessionId(null); setSelectedSessionMeta(null); setReviewDiffs([]) }
      }
      const launchComposerPrefs = task.context.composerPrefs
      const launchSessionComposer = task.context.sessionComposer
      const launchReviewDiffs = resumeSessionId ? owner.reviewDiffs : []
      const uiModel = launchComposerPrefs.model.trim()
      const thirdPartyLaunchModel =
        thirdPartyReady && uiModel
          ? resolveThirdPartyComposerLaunchModel(thirdPartyApi, uiModel)
          : thirdPartyReady
            ? resolveThirdPartyDefaultLaunchModel(thirdPartyApi)
            : ""
      const uiEffort = launchComposerPrefs.effort.trim()
      const launchEffort =
        thirdPartyReady &&
        thirdPartyApi.inputFormat === "openai-chat-completions" &&
        uiEffort === "max"
          ? "xhigh"
          : uiEffort
      const model =
        (thirdPartyReady ? thirdPartyLaunchModel : uiModel) || null
      const launchPermissionMode = task.context.permissionMode
      const claudeFeatureControls = !(thirdPartyReady && thirdPartyApi.inputFormat === "openai-chat-completions")
      const launchSettings = claudeFeatureControls ? runtimeSettingsPatch(launchComposerPrefs, {}) : {}
      guard()
      const id = crypto.randomUUID()
      createdRuntimeId = id
      const baseRunState = owner.state
      const resumedSubagents = settleSubagentRegistryForResume(
        baseRunState.subagents
      )
      const runState =
        resumedSubagents === baseRunState.subagents
          ? baseRunState
          : { ...baseRunState, subagents: resumedSubagents }
      const run: RunningSession = {
        // Do not cache init commands under preflight identity: the selected
        // installation may change before the backend captures its executable.
        commandScope: { cwd: project.cwd, cliFingerprint: "", configuration: apiLaunchProfileKey, generation: slashCommandGeneration() },
        owner,
        runtimeId: id,
        project,
        jsonlSessionId: fork ? null : resumeSessionId,
        launchModel: model,
        launchComposerPrefs: cloneComposerPrefs(launchComposerPrefs),
        launchPermissionMode,
        actualConfig: {}, capabilities: null, canonicalModels: {}, configurationUpdate: null,
        streamMetrics: new StreamMetrics(),
        suggestionTracker: new PromptSuggestionTracker({ conversationKey: owner.key, runtimeId: id, generation: id }, cfg.promptSuggestionsEnabled),
        suggestionTurnId: task.attemptId, contextSummary: null, contextLoading: false, contextError: null, contextGeneration: 0,
        compactBoundary: null, compacting: false,
        apiProfileKey,
        planUsageEpoch: planUsage.getEpoch(),
        providerLabel: thirdPartyReady ? thirdPartyApi.providerName || "第三方 API" : "官方 Claude",
        titleModels: titleModelCandidates(thirdPartyReady ? thirdPartyApi : null),
        apiLaunchProfileKey,
        selectedSessionMeta: resumeSessionId ? owner.selectedSessionMeta : null,
        state: runState,
        activeInputId: null,
        deferredResultIds: new Set(),
        turnActive: false,
        subagents: resumedSubagents,
        streaming: false,
        interrupting: false,
        interruptTimer: null,
        pendingPermissionRequestIds: new Set(),
        publication: null,
        phase: { kind: "starting", since: Date.now() },
        permissionSince: null,
        timings: {},
        unlisten: [],
        permissionMode: launchPermissionMode,
        permissionModeSource: owner.permissionModeSource,
        composerPrefs: launchComposerPrefs,
        sessionComposer: launchSessionComposer,
        collabMcpEnabled: collabCfg.enabled,
        reviewLifecycle: null,
        reviewStatus: { id: null, state: "unavailable", reason: "尚未建立本轮文件审查" },
        reviewUnreliableReason: null,
        reviewDiffs: launchReviewDiffs,
        upstreamStatus: null
      }
      run.suggestionTracker.beginTurn(task.attemptId)
      run.publication = new FramePublication(() => {
        if (activeRuntimeIdRef.current === run.runtimeId) dispatch({ kind: "replace_state", state: run.state })
      })
      run.reviewLifecycle = createRunReview(run)
      owner.runtimeId = id
      computerUse.registerRuntime(id, owner.key)
      owner.profileRevision = apiLaunchProfileKey
      runningSessionsRef.current.set(id, run)
      if (foreground()) {
        collabMcpEnabledRef.current = collabCfg.enabled
        activeRuntimeIdRef.current = id
        sessionIdRef.current = id
        setSessionId(id)
        stateRef.current = runState
        dispatch({ kind: "replace_state", state: runState })
      }
      setRunningTick((tick) => tick + 1)
      await listenToSession(run, services)
      guard()
      const runtimeCapabilities = await spawnSession({
        runtimeId: id,
        computerUseEnabled: task.context.computerUseEnabled && computerUse.isEnabled(),
        forkSession: !!fork,
        promptSuggestions: cfg.promptSuggestionsEnabled,
        resumeSessionAt: fork?.resumeAt,
        cwd: project.cwd,
        model,
        effort: launchEffort || null,
        ultracode: launchSettings.ultracode,
        enableWorkflows: launchSettings.enableWorkflows,
        fastMode: launchSettings.fastMode,
        modelSettings: launchSettings.modelSettings,
        permissionMode: launchPermissionMode,
        resumeSessionId,
        env: Object.keys(env).length > 0 ? env : null,
        permissionMcpEnabled: cfg.permissionMcpEnabled,
        permissionPromptTool: cfg.permissionPromptTool.trim() || null,
        mcpConfig: cfg.permissionMcpConfig.trim() || null,
        collabMcpEnabled: collabCfg.enabled,
        collabProviderPaths: providerPathEnv(collabCfg),
        collabEnabledProviders: enabledProviderList(collabCfg),
        collabSettings: collabCfg.enabled
          ? toCollabRuntimeSettings(collabCfg, launchPermissionMode)
          : undefined
      })
      if (runningSessionsRef.current.get(id) !== run) return null
      owner.fork = null
      run.capabilities = runtimeCapabilities
      run.commandScope.cliFingerprint = runtimeCapabilities.fingerprint
      // A resumed transcript can also contain the previous process's init.
      const init = latestSessionInit(run.state)
      if (init?.runtimeId === id) saveSlashCommandsCache(init.slashCommands, run.commandScope)
      if (run.capabilities.runtimeSettingsControl === "supported") {
        if (run.apiProfileKey === "official") {
          void getSessionModels(id).then((models) => {
            if (runningSessionsRef.current.get(id) !== run || !models.length) return
            run.modelCatalog = sessionModelCatalog(models, launchComposerPrefs.model)
            run.canonicalModels = { ...run.modelCatalog.canonical, ...run.canonicalModels }
            setRunningTick((tick) => tick + 1)
          }).catch((error) => {
            if (runningSessionsRef.current.get(id) === run) console.warn("CLI 未返回模型列表，使用内置选项", error)
          })
        }
        let mutationStarted = false
        try {
          const viewGeneration = switchTokenRef.current
          const observed = await getSessionRuntimeSettings(id)
          const defaults = await loadGlobalDefault(project.cwd, observed)
          if (foreground() && viewGeneration === switchTokenRef.current && runningSessionsRef.current.get(id) === run) setGlobalDefault(defaults)
          if (runningSessionsRef.current.get(id) === run) {
            recordRuntimeSettings(run, observed, launchComposerPrefs.model)
            const compactPatch = runtimeSettingsPatch(launchComposerPrefs, run.canonicalModels).modelSettings
            if (compactPatch && claudeFeatureControls && run.capabilities.autoCompactWindow === "supported") {
              mutationStarted = true
              const confirmed = await applySessionRuntimeSettings(id, { modelSettings: compactPatch })
              if (runningSessionsRef.current.get(id) === run) recordRuntimeSettings(run, confirmed, launchComposerPrefs.model)
            }
          }
        } catch (error) {
          if (mutationStarted) throw error
          console.warn("读取会话实际配置失败:", error)
        }
      }
      setRunningTick((tick) => tick + 1)
      if (foreground()) pendingForkRef.current = null
      if (task.controller.signal.aborted) {
        await closeRunningSession(id, { preserveConversationState: true })
        return null
      }
      guard()
      if (!runningSessionsRef.current.has(id)) return null
      return id
    } catch (e) {
      if (createdRuntimeId && runningSessionsRef.current.has(createdRuntimeId)) {
        await closeRunningSession(createdRuntimeId).catch((err) =>
          console.error(err)
        )
      }
      throw e
    }
  }

  const startingSessionsRef = useRef(new Map<string, Promise<string | null>>())
  return function ensureSession(owner: ConversationOwner, task: SubmittedInput<InputContext>): Promise<string | null> {
    const existing = startingSessionsRef.current.get(owner.key)
    if (existing) return existing
    const pending = startSession(owner, task).finally(() => { startingSessionsRef.current.delete(owner.key) })
    startingSessionsRef.current.set(owner.key, pending)
    return pending
  }
}

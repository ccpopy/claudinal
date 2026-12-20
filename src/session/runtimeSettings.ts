import { canApplyRuntimePatch, filterComposerRuntimePatch } from "@/lib/composerCapabilities"
import type { SessionRuntimeSettings, SessionSettingsPatch } from "@/lib/ipc"
import { loadSettings } from "@/lib/settings"
import {
  fallbackComposerPrefsForApiProfile, PERSISTED_EFFORTS, type ComposerRuntimeConfig,
  type ComposerPrefs
} from "@/lib/composerPrefs"
import {
  loadThirdPartyApiStore, OFFICIAL_PROVIDER_ID, thirdPartyApiConnectionProfileKey,
  thirdPartyApiRuntimeProfileKey
} from "@/lib/thirdPartyApi"
import type { ClaudeEvent } from "@/types/events"
import type { InputContext, RunningSession } from "@/session/types"

const ONE_MILLION_CONTEXT_SUFFIX = "[1m]"

function stripOneMillionContextSuffix(model: string): string {
  return model.endsWith(ONE_MILLION_CONTEXT_SUFFIX)
    ? model.slice(0, -ONE_MILLION_CONTEXT_SUFFIX.length)
    : model
}

export function eventWithLaunchModelIntent(
  run: RunningSession,
  ev: ClaudeEvent
): ClaudeEvent {
  const launchModel = run.launchModel?.trim()
  if (!launchModel || !launchModel.endsWith(ONE_MILLION_CONTEXT_SUFFIX)) return ev
  if (
    (ev as { type?: string }).type !== "system" ||
    (ev as { subtype?: string }).subtype !== "init"
  ) {
    return ev
  }
  const eventModel = (ev as { model?: unknown }).model
  if (
    typeof eventModel !== "string" ||
    eventModel.trim() !== stripOneMillionContextSuffix(launchModel)
  ) {
    return ev
  }
  return { ...ev, requested_model: launchModel }
}

export function currentAuthorizationRevision(): string {
  const cfg = loadSettings()
  const raw = JSON.stringify([cfg.permissionMcpEnabled, cfg.permissionPromptTool, cfg.permissionMcpConfig])
  let hash = 2166136261
  for (let i = 0; i < raw.length; i++) hash = Math.imul(hash ^ raw.charCodeAt(i), 16777619)
  return `permission-transport:${(hash >>> 0).toString(16)}`
}

export function currentApiProfileKey(providerId?: string): string {
  const store = loadThirdPartyApiStore()
  const selectedId = providerId ?? store.activeProviderId
  if (selectedId === OFFICIAL_PROVIDER_ID) return "official"
  const provider = store.providers.find((p) => p.id === selectedId)
  if (!provider) return `missing:${selectedId}`
  return thirdPartyApiConnectionProfileKey({ ...provider, enabled: true })
}

export function currentApiLaunchProfileKey(providerId?: string): string {
  const store = loadThirdPartyApiStore()
  const selectedId = providerId ?? store.activeProviderId
  if (selectedId === OFFICIAL_PROVIDER_ID) return "official"
  const provider = store.providers.find((p) => p.id === selectedId)
  if (!provider) return `missing:${selectedId}`
  return thirdPartyApiRuntimeProfileKey({ ...provider, enabled: true })
}

export function submissionTargetLabel(context: InputContext): string {
  const provider = loadThirdPartyApiStore().providers.find((item) => item.id === context.providerId)
  let endpoint = "官方 Claude"
  if (context.providerId !== OFFICIAL_PROVIDER_ID) {
    try { const url = new URL(provider?.requestUrl ?? ""); endpoint = `${url.origin}${url.pathname}` }
    catch { endpoint = "提供商地址不可用" }
  }
  return `${provider?.providerName || "官方 Claude"} · ${endpoint}\n模型：${context.composerPrefs.model || "默认"}，思考强度：${context.composerPrefs.effort || "默认"}，权限：${context.permissionMode}`
}

export function currentComposerDefault(globalDefault: ComposerPrefs): ComposerPrefs {
  return fallbackComposerPrefsForApiProfile(currentApiProfileKey(), globalDefault)
}

export function sidecarApiProfileKey(sidecar: unknown): string | null {
  if (!sidecar || typeof sidecar !== "object") return null
  const connectionRaw = (sidecar as { apiConnectionProfileKey?: unknown })
    .apiConnectionProfileKey
  if (typeof connectionRaw === "string" && connectionRaw.trim()) {
    return connectionRaw.trim()
  }
  const raw = (sidecar as { apiProfileKey?: unknown }).apiProfileKey
  return typeof raw === "string" && raw.trim() ? raw.trim() : null
}

export function sidecarApiLaunchProfileKey(sidecar: unknown): string | null {
  if (!sidecar || typeof sidecar !== "object") return null
  const raw = (sidecar as { apiLaunchProfileKey?: unknown }).apiLaunchProfileKey
  if (typeof raw === "string" && raw.trim()) return raw.trim()
  return sidecarApiProfileKey(sidecar)
}

export function cloneComposerPrefs(prefs: ComposerPrefs): ComposerPrefs { return structuredClone(prefs) }

export function nullableComposerPrefs(prefs: ComposerPrefs): ComposerPrefs | null {
  return prefs.model || prefs.effort || prefs.ultracode !== undefined || prefs.enableWorkflows !== undefined || prefs.fastMode !== undefined
    || prefs.autoCompactWindow !== undefined || prefs.modelEfforts || prefs.modelAutoCompactWindows ? prefs : null
}

export function sameComposerPrefs(a: ComposerPrefs, b: ComposerPrefs): boolean {
  // Per-model history and settings provenance never change a running request.
  return a.model === b.model && a.effort === b.effort && a.ultracode === b.ultracode
    && a.fastMode === b.fastMode && a.enableWorkflows === b.enableWorkflows && a.autoCompactWindow === b.autoCompactWindow
}

export function recordRuntimeSettings(run: RunningSession, observed: SessionRuntimeSettings, model: string) {
  run.actualConfig = {
    ...observed.applied,
    flagSettings: observed.sources.find((layer) => layer.source === "flagSettings")?.settings,
    policySettings: observed.sources.find(({ source }) => source === "policySettings" || source === "managedSettings")?.settings,
    fastModeState: observed.fastModeState ?? undefined,
    fastModeDisabledReason: observed.fastModeDisabledReason ?? undefined
  }
  const resolved = observed.applied.model
  if (resolved && /^claude-[^\s]+$/.test(resolved)) run.canonicalModels[model] = resolved
}

/** Returns whether the reported Fast state changed, so callers rerender only then. */
export function applyFastModeReport(actual: ComposerRuntimeConfig, report: { fast_mode_state?: unknown; fast_mode_disabled_reason?: unknown }): boolean {
  const state = report.fast_mode_state
  if (state !== "off" && state !== "on" && state !== "cooldown") return false
  const raw = report.fast_mode_disabled_reason
  const reason = typeof raw === "string" && ["not_first_party", "model_not_allowed", "extra_usage_disabled",
    "network_error", "sdk_opt_in_required", "disabled_by_env", "pending", "free", "preference", "unknown"].includes(raw)
    ? raw : undefined
  if (actual.fastModeState === state && actual.fastModeDisabledReason === reason) return false
  actual.fastModeState = state
  actual.fastModeDisabledReason = reason
  return true
}

export function runtimeSettingsPatch(prefs: ComposerPrefs, canonicalModels: Record<string, string>, actual?: ComposerRuntimeConfig): SessionSettingsPatch {
  const settings: SessionSettingsPatch = {}
  if (PERSISTED_EFFORTS.has(prefs.effort)) settings.effortLevel = prefs.effort as SessionSettingsPatch["effortLevel"]
  const ultracode = prefs.ultracode ?? actual?.ultracodeRequested ?? actual?.ultracode
  if (ultracode !== undefined) settings.ultracode = ultracode
  if (prefs.fastMode !== undefined) settings.fastMode = prefs.fastMode
  if (prefs.enableWorkflows !== undefined) settings.enableWorkflows = prefs.enableWorkflows
  const canonical = canonicalModels[prefs.model] ?? prefs.model.replace(/\[1m\]$/i, "")
  if (/^claude-[^\s]+$/.test(canonical) && prefs.autoCompactWindow !== undefined) {
    settings.modelSettings = { [canonical]: { autoCompactWindow: prefs.autoCompactWindow } }
  }
  return settings
}

export function hotRuntimePatch(run: RunningSession, openaiCompatible: boolean): SessionSettingsPatch | null {
  if (run.capabilities?.runtimeSettingsControl !== "supported" || run.permissionMode !== run.launchPermissionMode) return null
  const { composerPrefs: next, launchComposerPrefs: previous } = run
  const changeModel = next.model !== previous.model
  if (changeModel && (run.apiProfileKey !== "official" || !run.modelCatalog?.capabilities[next.model])) return null

  // apply_flag_settings merges fields. Omission cannot undo a previous override.
  const patch = filterComposerRuntimePatch(runtimeSettingsPatch(next, run.canonicalModels, run.actualConfig), run.capabilities, openaiCompatible)
  if (!canApplyRuntimePatch(patch)) return null
  if ((next.effort !== previous.effort || (changeModel && next.effort)) && !patch.effortLevel) return null
  for (const key of ["enableWorkflows", "fastMode", "ultracode"] as const) {
    if (next[key] !== previous[key] && (next[key] === undefined || patch[key] === undefined)) return null
  }
  if (next.autoCompactWindow !== previous.autoCompactWindow && !patch.modelSettings
    && (!changeModel || next.autoCompactWindow !== undefined)) return null
  return changeModel || Object.keys(patch).length ? patch : null
}

export function confirmSelection(run: RunningSession, selected: ComposerPrefs, observed?: SessionRuntimeSettings) {
  if (observed) recordRuntimeSettings(run, observed, selected.model)
  if (selected.model !== run.launchComposerPrefs.model) {
    run.launchModel = selected.model || null
    run.contextGeneration++
    run.contextSummary = null
    run.contextLoading = false
    run.contextError = null
  }
  run.launchComposerPrefs = selected
}

import type { AppSettings } from "@/lib/settings"
import { emitSettingsBus } from "@/lib/settingsBus"

const KEY = "claudinal.collaboration.settings"

export const CURRENT_COLLAB_SETTINGS_VERSION = 2

export type SessionPermissionMode = AppSettings["defaultPermissionMode"]

export type BuiltInCollabProviderId =
  | "antigravity"
  | "codex"
  | "claude"
  | "opencode"

export const BUILTIN_COLLAB_PROVIDERS: readonly BuiltInCollabProviderId[] = [
  "antigravity",
  "codex",
  "claude",
  "opencode"
] as const

export type CollabProviderId = BuiltInCollabProviderId | (string & {})

export type CollabWorkspaceMode = "inherit" | "worktree"

export type CollabPermissionPolicy =
  | "follow_session"
  | "ask_user"
  | "auto_allow"
  | "read_only"

export type ResolvedCollabPermissionPolicy =
  | "ask_user"
  | "auto_allow"
  | "read_only"

export interface EffectiveCollabPolicy {
  writeAllowed: boolean
  permissionPolicy: ResolvedCollabPermissionPolicy
  fullAccess: boolean
}

export interface CustomAcpProviderConfig {
  id: string
  label: string
  command: string
  args: string[]
  env: Record<string, string>
  responsibilityScope: string
  enabled: boolean
}

export interface CollabSettings {
  settingsVersion?: number
  enabled: boolean
  defaultProvider: CollabProviderId
  enabledProviders: Record<BuiltInCollabProviderId, boolean>
  providerPaths: Record<BuiltInCollabProviderId, string>
  providerResponsibilityScopes: Record<BuiltInCollabProviderId, string>
  customAcpProviders: CustomAcpProviderConfig[]
  allowWrites: boolean
  defaultResponsibilityScope: string
  defaultAllowedPaths: string[]
  defaultWorkspaceMode: CollabWorkspaceMode
  defaultPermissionPolicy: CollabPermissionPolicy
  maxWorkers: number
  maxChallengeRounds: number
}

export interface CollabRuntimeSettings {
  enabled: boolean
  defaultProvider: CollabProviderId
  enabledProviders: string[]
  providerPaths: Record<string, string>
  providerResponsibilityScopes: Record<string, string>
  customAcpProviders: CustomAcpProviderConfig[]
  allowWrites: boolean
  defaultResponsibilityScope: string
  defaultAllowedPaths: string[]
  defaultWorkspaceMode: CollabWorkspaceMode
  defaultPermissionPolicy: CollabPermissionPolicy
  sessionPermissionMode?: SessionPermissionMode | null
  maxWorkers: number
  maxChallengeRounds: number
}

export interface AcpProviderPreset {
  id: string
  label: string
  command: string
  args: string[]
  env: Record<string, string>
  responsibilityScope: string
  note?: string
}

export const MIN_COLLAB_WORKERS = 1
export const MAX_COLLAB_WORKERS = 10
export const MIN_CHALLENGE_ROUNDS = 1
export const MAX_CHALLENGE_ROUNDS = 5

export const ACP_PROVIDER_PRESETS: readonly AcpProviderPreset[] = [
  {
    id: "codex-acp",
    label: "Codex ACP",
    command: "npx",
    args: ["-y", "@agentclientprotocol/codex-acp"],
    env: {},
    responsibilityScope:
      "通过官方 ACP 适配器运行 Codex，负责代码实现、重构与结构化测试验证。",
    note: "若本机已全局安装 codex-acp，可将启动命令直接改为 codex-acp 并清空参数。"
  },
  {
    id: "goose",
    label: "Goose (ACP)",
    command: "goose",
    args: ["acp"],
    env: {},
    responsibilityScope:
      "通过 Goose ACP 执行任务分析、脚本自动化或替代代码实现。"
  },
  {
    id: "cursor-agent",
    label: "Cursor Agent (ACP)",
    command: "cursor-agent",
    args: ["acp"],
    env: {},
    responsibilityScope:
      "通过 Cursor Agent ACP 进行跨文件代码理解、评审或定向改动。"
  },
  {
    id: "kimi",
    label: "Kimi (ACP)",
    command: "kimi",
    args: ["acp"],
    env: {},
    responsibilityScope:
      "通过 Kimi ACP 负责长文档梳理、方案评审与中文技术讨论。"
  },
  {
    id: "qwen-code",
    label: "Qwen Code (ACP)",
    command: "qwen-code",
    args: ["--acp"],
    env: {},
    responsibilityScope:
      "通过 Qwen Code ACP 负责代码实现、重构对比与测试补充。"
  },
  {
    id: "grok",
    label: "Grok (ACP)",
    command: "grok",
    args: ["agent", "stdio"],
    env: {},
    responsibilityScope:
      "通过 Grok ACP 参与方案讨论、代码排查与独立视角审查。"
  },
  {
    id: "gemini-acp",
    label: "Gemini CLI (ACP · 仅 API Key / Vertex)",
    command: "gemini",
    args: ["--acp"],
    env: {},
    responsibilityScope:
      "仅在配置 GEMINI_API_KEY 或 Vertex AI 时负责长上下文分析与评审，默认只读。",
    note: "Gemini CLI 个人 Google OAuth 已弃用，仅支持 API Key / Vertex AI；日常推荐使用内置的 Antigravity。"
  }
] as const

const LEGACY_DEFAULT_RESPONSIBILITY_SCOPES = new Set([
  "只读分析，给出建议，不修改文件。",
  "只读分析、给出建议，不修改文件。"
])

const LEGACY_ANTIGRAVITY_RESPONSIBILITY_SCOPES = new Set([
  "负责架构设计、长上下文阅读、深度代码评审与跨 Agent 技术讨论，默认优先只读。",
  "架构设计、通读大段代码、深度代码评审，默认只读。"
])

export const DEFAULT_COLLAB_SETTINGS: CollabSettings = {
  settingsVersion: CURRENT_COLLAB_SETTINGS_VERSION,
  enabled: false,
  defaultProvider: "antigravity",
  enabledProviders: {
    antigravity: true,
    codex: false,
    claude: true,
    opencode: false
  },
  providerPaths: {
    antigravity: "",
    codex: "",
    claude: "",
    opencode: ""
  },
  providerResponsibilityScopes: {
    antigravity: "前端界面、架构设计、长上下文阅读与深度评审。",
    codex: "后端逻辑、复杂代码实现、重构与自动化测试。",
    claude: "任务拆解、接口对齐、分工统筹与独立代码审核。",
    opencode: "使用其他模型做替代实现或交叉验证。"
  },
  customAcpProviders: [],
  allowWrites: true,
  defaultResponsibilityScope:
    "按分配边界完成实现、分析或审核任务，不越界改动无关文件。",
  defaultAllowedPaths: [],
  defaultWorkspaceMode: "inherit",
  defaultPermissionPolicy: "follow_session",
  maxWorkers: 4,
  maxChallengeRounds: 3
}

export function resolveEffectiveCollabPolicy(
  settings: Pick<CollabSettings, "allowWrites" | "defaultPermissionPolicy">,
  sessionPermissionMode?: SessionPermissionMode | null
): EffectiveCollabPolicy {
  const isFullAccessSession =
    sessionPermissionMode === "bypassPermissions" ||
    sessionPermissionMode === "fullAccess"

  switch (settings.defaultPermissionPolicy) {
    case "follow_session":
      if (isFullAccessSession) {
        return {
          writeAllowed: true,
          permissionPolicy: "auto_allow",
          fullAccess: true
        }
      }
      if (sessionPermissionMode === "acceptEdits") {
        return {
          writeAllowed: true,
          permissionPolicy: "auto_allow",
          fullAccess: false
        }
      }
      if (sessionPermissionMode === "plan") {
        return {
          writeAllowed: false,
          permissionPolicy: "read_only",
          fullAccess: false
        }
      }
      return {
        writeAllowed: true,
        permissionPolicy: "ask_user",
        fullAccess: false
      }

    case "read_only":
      return {
        writeAllowed: false,
        permissionPolicy: "read_only",
        fullAccess: false
      }

    case "auto_allow":
      return {
        writeAllowed: settings.allowWrites,
        permissionPolicy: settings.allowWrites ? "auto_allow" : "read_only",
        fullAccess: isFullAccessSession && settings.allowWrites
      }

    case "ask_user":
    default:
      return {
        writeAllowed: settings.allowWrites,
        permissionPolicy: settings.allowWrites ? "ask_user" : "read_only",
        fullAccess: false
      }
  }
}

export function isBuiltInCollabProviderId(
  value: string
): value is BuiltInCollabProviderId {
  return (BUILTIN_COLLAB_PROVIDERS as readonly string[]).includes(value)
}

export function clampMaxWorkers(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return DEFAULT_COLLAB_SETTINGS.maxWorkers
  }
  return Math.min(
    MAX_COLLAB_WORKERS,
    Math.max(MIN_COLLAB_WORKERS, Math.round(value))
  )
}

export function clampMaxChallengeRounds(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return DEFAULT_COLLAB_SETTINGS.maxChallengeRounds
  }
  return Math.min(
    MAX_CHALLENGE_ROUNDS,
    Math.max(MIN_CHALLENGE_ROUNDS, Math.round(value))
  )
}

export function loadCollabSettings(): CollabSettings {
  try {
    if (typeof localStorage === "undefined") return cloneDefault()
    const raw = localStorage.getItem(KEY)
    if (!raw) return cloneDefault()
    const parsed: unknown = JSON.parse(raw)
    if (!isRecord(parsed)) {
      return cloneDefault()
    }
    return normalizeCollabSettings(parsed)
  } catch {
    return cloneDefault()
  }
}

export function saveCollabSettings(settings: CollabSettings): void {
  const normalized = normalizeCollabSettings(settings)
  if (typeof localStorage !== "undefined") {
    localStorage.setItem(KEY, JSON.stringify(normalized))
  }
  emitSettingsBus("settings")
}

export function providerPathEnv(settings: CollabSettings): Record<string, string> {
  const out: Record<string, string> = {}
  for (const provider of BUILTIN_COLLAB_PROVIDERS) {
    const rawPath = settings.providerPaths[provider]
    if (typeof rawPath !== "string") continue
    const trimmed = rawPath.trim()
    if (trimmed) out[provider] = trimmed
  }
  return out
}

export function enabledProviderList(settings: CollabSettings): CollabProviderId[] {
  const out: CollabProviderId[] = []
  const seen = new Set<string>()

  for (const provider of BUILTIN_COLLAB_PROVIDERS) {
    if (settings.enabledProviders[provider]) {
      out.push(provider)
      seen.add(provider)
    }
  }

  for (const custom of settings.customAcpProviders ?? []) {
    if (!custom.enabled) continue
    const id = custom.id.trim()
    if (!id || seen.has(id)) continue
    out.push(id)
    seen.add(id)
  }

  return out
}

export function isProviderEnabled(
  settings: CollabSettings,
  providerId: CollabProviderId
): boolean {
  if (isBuiltInCollabProviderId(providerId)) {
    return Boolean(settings.enabledProviders[providerId])
  }
  const normalized = providerId.trim()
  if (!normalized) return false
  return settings.customAcpProviders.some(
    (item) => item.id.trim() === normalized && item.enabled
  )
}

export function toCollabRuntimeSettings(
  cfg: CollabSettings,
  sessionPermissionMode?: SessionPermissionMode | null
): CollabRuntimeSettings {
  const normalized = normalizeCollabSettings(cfg)
  const providerResponsibilityScopes: Record<string, string> = {}

  for (const provider of BUILTIN_COLLAB_PROVIDERS) {
    providerResponsibilityScopes[provider] =
      normalized.providerResponsibilityScopes[provider]
  }

  const customAcpProviders: CustomAcpProviderConfig[] = []
  const seenCustomIds = new Set<string>(BUILTIN_COLLAB_PROVIDERS)

  for (const item of normalized.customAcpProviders) {
    const id = item.id.trim()
    const command = item.command.trim()
    if (!id || !command || seenCustomIds.has(id)) continue
    seenCustomIds.add(id)
    customAcpProviders.push({
      id,
      label: item.label.trim() || id,
      command,
      args: [...item.args],
      env: { ...item.env },
      responsibilityScope: item.responsibilityScope,
      enabled: item.enabled
    })
    providerResponsibilityScopes[id] = item.responsibilityScope
  }

  const enabledProviders = enabledProviderList({
    ...normalized,
    customAcpProviders
  })

  return {
    enabled: normalized.enabled,
    defaultProvider: normalizeDefaultProvider(
      normalized.defaultProvider,
      customAcpProviders
    ),
    enabledProviders,
    providerPaths: providerPathEnv(normalized),
    providerResponsibilityScopes,
    customAcpProviders,
    allowWrites: normalized.allowWrites,
    defaultResponsibilityScope: normalized.defaultResponsibilityScope,
    defaultAllowedPaths: [...normalized.defaultAllowedPaths],
    defaultWorkspaceMode: normalized.defaultWorkspaceMode,
    defaultPermissionPolicy: normalized.defaultPermissionPolicy,
    sessionPermissionMode: sessionPermissionMode ?? null,
    maxWorkers: normalized.maxWorkers,
    maxChallengeRounds: normalized.maxChallengeRounds
  }
}

function cloneDefault(): CollabSettings {
  return {
    ...DEFAULT_COLLAB_SETTINGS,
    enabledProviders: { ...DEFAULT_COLLAB_SETTINGS.enabledProviders },
    providerPaths: { ...DEFAULT_COLLAB_SETTINGS.providerPaths },
    providerResponsibilityScopes: {
      ...DEFAULT_COLLAB_SETTINGS.providerResponsibilityScopes
    },
    customAcpProviders: [],
    defaultAllowedPaths: [...DEFAULT_COLLAB_SETTINGS.defaultAllowedPaths]
  }
}

function normalizeCollabSettings(
  raw: Record<string, unknown> | CollabSettings
): CollabSettings {
  const defaults = cloneDefault()
  const source = raw as Record<string, unknown>

  const rawEnabled = isRecord(source.enabledProviders)
    ? source.enabledProviders
    : {}
  const enabledProviders: Record<BuiltInCollabProviderId, boolean> = {
    antigravity:
      typeof rawEnabled.antigravity === "boolean"
        ? rawEnabled.antigravity
        : typeof rawEnabled.gemini === "boolean"
          ? rawEnabled.gemini
          : defaults.enabledProviders.antigravity,
    codex:
      typeof rawEnabled.codex === "boolean"
        ? rawEnabled.codex
        : defaults.enabledProviders.codex,
    claude:
      typeof rawEnabled.claude === "boolean"
        ? rawEnabled.claude
        : defaults.enabledProviders.claude,
    opencode:
      typeof rawEnabled.opencode === "boolean"
        ? rawEnabled.opencode
        : defaults.enabledProviders.opencode
  }

  const rawPaths = isRecord(source.providerPaths) ? source.providerPaths : {}
  const providerPaths: Record<BuiltInCollabProviderId, string> = {
    antigravity:
      typeof rawPaths.antigravity === "string"
        ? rawPaths.antigravity
        : defaults.providerPaths.antigravity,
    codex:
      typeof rawPaths.codex === "string"
        ? rawPaths.codex
        : defaults.providerPaths.codex,
    claude:
      typeof rawPaths.claude === "string"
        ? rawPaths.claude
        : defaults.providerPaths.claude,
    opencode:
      typeof rawPaths.opencode === "string"
        ? rawPaths.opencode
        : defaults.providerPaths.opencode
  }

  const rawScopes = isRecord(source.providerResponsibilityScopes)
    ? source.providerResponsibilityScopes
    : {}
  const providerResponsibilityScopes: Record<BuiltInCollabProviderId, string> = {
    antigravity:
      typeof rawScopes.antigravity === "string"
        ? rawScopes.antigravity
        : defaults.providerResponsibilityScopes.antigravity,
    codex:
      typeof rawScopes.codex === "string"
        ? rawScopes.codex
        : defaults.providerResponsibilityScopes.codex,
    claude:
      typeof rawScopes.claude === "string"
        ? rawScopes.claude
        : defaults.providerResponsibilityScopes.claude,
    opencode:
      typeof rawScopes.opencode === "string"
        ? rawScopes.opencode
        : defaults.providerResponsibilityScopes.opencode
  }

  const customAcpProviders = normalizeCustomAcpProviders(
    source.customAcpProviders
  )

  const defaultAllowedPaths = Array.isArray(source.defaultAllowedPaths)
    ? source.defaultAllowedPaths
        .filter((path): path is string => typeof path === "string")
        .map((path) => path.trim())
        .filter(Boolean)
    : defaults.defaultAllowedPaths

  let allowWrites =
    typeof source.allowWrites === "boolean"
      ? source.allowWrites
      : defaults.allowWrites
  let defaultResponsibilityScope =
    typeof source.defaultResponsibilityScope === "string"
      ? source.defaultResponsibilityScope
      : defaults.defaultResponsibilityScope
  let defaultPermissionPolicy = normalizePermissionPolicy(
    source.defaultPermissionPolicy
  )

  const parsedVersion =
    typeof source.settingsVersion === "number" &&
    Number.isFinite(source.settingsVersion)
      ? source.settingsVersion
      : 0

  if (parsedVersion < CURRENT_COLLAB_SETTINGS_VERSION) {
    const matchesLegacyRestrictiveDefaults =
      source.allowWrites === false &&
      (source.defaultPermissionPolicy === "ask_user" ||
        source.defaultPermissionPolicy === undefined) &&
      defaultAllowedPaths.length === 0

    if (matchesLegacyRestrictiveDefaults) {
      defaultPermissionPolicy = "follow_session"
      allowWrites = true
      if (
        LEGACY_DEFAULT_RESPONSIBILITY_SCOPES.has(
          defaultResponsibilityScope.trim()
        )
      ) {
        defaultResponsibilityScope = defaults.defaultResponsibilityScope
      }
      if (
        LEGACY_ANTIGRAVITY_RESPONSIBILITY_SCOPES.has(
          providerResponsibilityScopes.antigravity.trim()
        )
      ) {
        providerResponsibilityScopes.antigravity =
          defaults.providerResponsibilityScopes.antigravity
      }
    }
  }

  return {
    settingsVersion: CURRENT_COLLAB_SETTINGS_VERSION,
    enabled:
      typeof source.enabled === "boolean" ? source.enabled : defaults.enabled,
    defaultProvider: normalizeDefaultProvider(
      typeof source.defaultProvider === "string"
        ? source.defaultProvider
        : defaults.defaultProvider,
      customAcpProviders
    ),
    enabledProviders,
    providerPaths,
    providerResponsibilityScopes,
    customAcpProviders,
    allowWrites,
    defaultResponsibilityScope,
    defaultAllowedPaths,
    defaultWorkspaceMode: normalizeWorkspaceMode(source.defaultWorkspaceMode),
    defaultPermissionPolicy,
    maxWorkers: clampMaxWorkers(source.maxWorkers),
    maxChallengeRounds: clampMaxChallengeRounds(source.maxChallengeRounds)
  }
}

function normalizeCustomAcpProviders(raw: unknown): CustomAcpProviderConfig[] {
  if (!Array.isArray(raw)) return []
  const out: CustomAcpProviderConfig[] = []
  const seenIds = new Set<string>(BUILTIN_COLLAB_PROVIDERS)

  for (const item of raw) {
    if (!isRecord(item)) continue
    const id = typeof item.id === "string" ? item.id.trim() : ""
    if (!id || seenIds.has(id)) continue
    seenIds.add(id)

    const label =
      typeof item.label === "string" && item.label.trim()
        ? item.label.trim()
        : id
    const command = typeof item.command === "string" ? item.command.trim() : ""
    const args = Array.isArray(item.args)
      ? item.args
          .filter((arg): arg is string => typeof arg === "string")
          .map((arg) => arg.trim())
          .filter(Boolean)
      : []
    const env: Record<string, string> = {}
    if (isRecord(item.env)) {
      for (const [key, value] of Object.entries(item.env)) {
        const trimmedKey = key.trim()
        if (trimmedKey && typeof value === "string") {
          env[trimmedKey] = value
        }
      }
    }
    const responsibilityScope =
      typeof item.responsibilityScope === "string"
        ? item.responsibilityScope
        : ""
    const enabled = typeof item.enabled === "boolean" ? item.enabled : true

    out.push({
      id,
      label,
      command,
      args,
      env,
      responsibilityScope,
      enabled
    })
  }

  return out
}

function normalizeDefaultProvider(
  value: string,
  customProviders: CustomAcpProviderConfig[]
): CollabProviderId {
  const trimmed = value.trim()
  if (trimmed === "gemini") return "antigravity"
  if (isBuiltInCollabProviderId(trimmed)) return trimmed
  if (customProviders.some((item) => item.id.trim() === trimmed)) {
    return trimmed
  }
  return DEFAULT_COLLAB_SETTINGS.defaultProvider
}

function normalizeWorkspaceMode(value: unknown): CollabWorkspaceMode {
  if (value === "worktree" || value === "inherit") return value
  return DEFAULT_COLLAB_SETTINGS.defaultWorkspaceMode
}

function normalizePermissionPolicy(value: unknown): CollabPermissionPolicy {
  if (
    value === "follow_session" ||
    value === "ask_user" ||
    value === "auto_allow" ||
    value === "read_only"
  ) {
    return value
  }
  return DEFAULT_COLLAB_SETTINGS.defaultPermissionPolicy
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value)
}

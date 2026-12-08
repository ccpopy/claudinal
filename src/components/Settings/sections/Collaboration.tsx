import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import {
  Bot,
  CheckCircle2,
  Circle,
  ExternalLink,
  Loader2,
  PlugZap,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Terminal,
  Trash2,
  XCircle
} from "lucide-react"
import { toast } from "sonner"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Select } from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import {
  collabDetectProvider,
  collabOpenProviderLogin,
  collabProbeAcpProvider,
  openExternal,
  type CollabProviderPathOverride,
  type CollabProviderProtocol,
  type CollabProviderStatus
} from "@/lib/ipc"
import {
  ACP_PROVIDER_PRESETS,
  BUILTIN_COLLAB_PROVIDERS,
  DEFAULT_COLLAB_SETTINGS,
  MAX_CHALLENGE_ROUNDS,
  MAX_COLLAB_WORKERS,
  MIN_CHALLENGE_ROUNDS,
  MIN_COLLAB_WORKERS,
  clampMaxChallengeRounds,
  clampMaxWorkers,
  enabledProviderList,
  isBuiltInCollabProviderId,
  isProviderEnabled,
  loadCollabSettings,
  providerPathEnv,
  saveCollabSettings,
  type AcpProviderPreset,
  type BuiltInCollabProviderId,
  type CollabPermissionPolicy,
  type CollabProviderId,
  type CollabSettings,
  type CollabWorkspaceMode,
  type CustomAcpProviderConfig
} from "@/lib/collabSettings"
import {
  SettingsCard,
  SettingsCardTitle,
  SettingsEmptyState,
  SettingsSection,
  SettingsSectionBody,
  SettingsSectionFooter,
  SettingsSectionHeader
} from "./layout"

interface BuiltInProviderMeta {
  id: BuiltInCollabProviderId
  label: string
  defaultProtocol: CollabProviderProtocol
  defaultPermissionCaveat?: string
}

export const BUILTIN_PROVIDER_METAS: readonly BuiltInProviderMeta[] = [
  {
    id: "antigravity",
    label: "Antigravity (ACP)",
    defaultProtocol: "acp",
    defaultPermissionCaveat:
      "Antigravity ACP 内置工具可能直接执行而跳过宿主审批回调，涉及写入的任务建议开启 Git Worktree 隔离。"
  },
  {
    id: "codex",
    label: "Codex",
    defaultProtocol: "native_codex"
  },
  {
    id: "claude",
    label: "Claude Code",
    defaultProtocol: "native_claude"
  },
  {
    id: "opencode",
    label: "OpenCode",
    defaultProtocol: "native_opencode"
  }
] as const

const WORKSPACE_MODE_OPTIONS: Array<{
  value: CollabWorkspaceMode
  label: string
}> = [
  { value: "inherit", label: "共享工作区（只读分析 / 轻量讨论推荐）" },
  { value: "worktree", label: "独立 Git Worktree（并行写入隔离）" }
]

const PERMISSION_POLICY_OPTIONS: Array<{
  value: CollabPermissionPolicy
  label: string
}> = [
  { value: "ask_user", label: "弹窗 / 面板审批（默认）" },
  { value: "auto_allow", label: "工作区内自动放行" },
  { value: "read_only", label: "只读拦截（禁止写入与高风险工具）" }
]

const PRESET_SELECT_OPTIONS = ACP_PROVIDER_PRESETS.map((preset) => ({
  value: preset.id,
  label: `${preset.label} · ${[preset.command, ...preset.args].join(" ")}`
}))

export function parseCustomAcpArgs(raw: string): string[] {
  return raw
    .split(/[\r\n\s]+/)
    .map((part) => part.trim())
    .filter(Boolean)
}

export function buildDefaultProviderOptions(
  cfg: CollabSettings
): Array<{ value: CollabProviderId; label: string }> {
  const options: Array<{ value: CollabProviderId; label: string }> =
    BUILTIN_PROVIDER_METAS.map((meta) => ({
      value: meta.id,
      label: meta.label
    }))

  const seen = new Set<string>(BUILTIN_COLLAB_PROVIDERS)

  for (const custom of cfg.customAcpProviders) {
    const id = custom.id.trim()
    if (!id || seen.has(id)) continue
    const baseLabel = custom.label.trim() || id
    const displayLabel = /acp/i.test(baseLabel)
      ? baseLabel
      : `${baseLabel} (ACP)`
    if (custom.enabled) {
      seen.add(id)
      options.push({
        value: id,
        label: displayLabel
      })
    } else if (cfg.defaultProvider === id) {
      seen.add(id)
      options.push({
        value: id,
        label: `${displayLabel}（未启用）`
      })
    }
  }

  return options
}

export function createCustomAcpFromPreset(
  preset: AcpProviderPreset,
  existing: CustomAcpProviderConfig[]
): CustomAcpProviderConfig {
  const id = nextUniqueCustomId(preset.id, existing)
  return {
    id,
    label: id === preset.id ? preset.label : `${preset.label} (${id})`,
    command: preset.command,
    args: [...preset.args],
    env: { ...preset.env },
    responsibilityScope: preset.responsibilityScope,
    enabled: true
  }
}

export function createBlankCustomAcp(
  existing: CustomAcpProviderConfig[]
): CustomAcpProviderConfig {
  const id = nextUniqueCustomId("custom-acp", existing)
  return {
    id,
    label: "自定义 ACP Agent",
    command: "",
    args: [],
    env: {},
    responsibilityScope: "按需参与分析、代码评审或限定路径实现。",
    enabled: true
  }
}

export function validateCollabSettingsForSave(cfg: CollabSettings): string | null {
  const seen = new Set<string>(BUILTIN_COLLAB_PROVIDERS)

  for (const custom of cfg.customAcpProviders) {
    const id = custom.id.trim()
    if (!id) {
      return "自定义 ACP Agent 的唯一 ID 不能为空"
    }
    if (isBuiltInCollabProviderId(id)) {
      return `自定义 ACP Agent 的 ID「${id}」与内置 Agent 冲突`
    }
    if (seen.has(id)) {
      return `自定义 ACP Agent 的 ID「${id}」重复，请修改后保存`
    }
    seen.add(id)

    if (custom.enabled && !custom.command.trim()) {
      return `已启用的自定义 ACP Agent「${custom.label.trim() || id}」必须填写启动命令`
    }
  }

  if (!isProviderEnabled(cfg, cfg.defaultProvider)) {
    return "默认 Agent 必须先在列表中启用"
  }

  return null
}

function nextUniqueCustomId(
  base: string,
  existing: CustomAcpProviderConfig[]
): string {
  const taken = new Set<string>([
    ...BUILTIN_COLLAB_PROVIDERS,
    ...existing.map((item) => item.id.trim()).filter(Boolean)
  ])
  if (!taken.has(base)) return base
  let suffix = 2
  while (taken.has(`${base}-${suffix}`)) {
    suffix += 1
  }
  return `${base}-${suffix}`
}

function buildOverrides(cfg: CollabSettings): CollabProviderPathOverride[] {
  return Object.entries(providerPathEnv(cfg)).map(([provider, path]) => ({
    provider,
    path
  }))
}

function isStatusReady(status: CollabProviderStatus | null): boolean {
  if (!status) return false
  return Boolean(status.ready || (status.installed && status.helpOk))
}

const TECHNICAL_ERROR_PATTERN =
  /失败|异常|错误|超时|stderr|exit\s+\d+|enoent|econn|etimedout|json-rpc|acp_auth_required|error:|failed/i

export function safeProviderStatusMessage(
  status: CollabProviderStatus | null
): string | null {
  if (!status || !isStatusReady(status)) return null
  const trimmed = status.message.trim()
  if (!trimmed || TECHNICAL_ERROR_PATTERN.test(trimmed)) return null
  return trimmed
}

export interface CollaborationViewProps {
  cfg: CollabSettings
  dirty: boolean
  providers: Record<string, CollabProviderStatus>
  checking: Set<string>
  probing: Set<string>
  openingLogin: Set<string>
  selectedPresetId: string
  argsDrafts: Record<number, string>
  onUpdate: (patch: Partial<CollabSettings>) => void
  onSelectPreset: (presetId: string) => void
  onAddPreset: () => void
  onAddBlankCustom: () => void
  onUpdateCustom: (
    index: number,
    patch: Partial<CustomAcpProviderConfig>,
    rawArgsText?: string
  ) => void
  onRemoveCustom: (index: number) => void
  onRefresh: () => void
  onResetScopes: () => void
  onProbeAcp: (providerId: string, label: string) => void
  onOpenLogin: (providerId: string) => void
  onOpenDocs: (docsUrl: string) => void
  onSave: () => void
}

export function CollaborationView({
  cfg,
  dirty,
  providers,
  checking,
  probing,
  openingLogin,
  selectedPresetId,
  argsDrafts,
  onUpdate,
  onSelectPreset,
  onAddPreset,
  onAddBlankCustom,
  onUpdateCustom,
  onRemoveCustom,
  onRefresh,
  onResetScopes,
  onProbeAcp,
  onOpenLogin,
  onOpenDocs,
  onSave
}: CollaborationViewProps) {
  const allowedPathsText = cfg.defaultAllowedPaths.join("\n")
  const enabledProviders = enabledProviderList(cfg)
  const defaultProviderOptions = buildDefaultProviderOptions(cfg)
  const selectedPreset =
    ACP_PROVIDER_PRESETS.find((preset) => preset.id === selectedPresetId) ??
    ACP_PROVIDER_PRESETS[0]
  const loading = checking.size > 0

  return (
    <SettingsSection>
      <SettingsSectionHeader
        icon={Bot}
        title="协同"
        description="通过蜂群与 ACP 协议调度外部 Agent，支持持久化多轮讨论、权限审批、工作区隔离与独立验证。"
        actions={
          <Button
            variant="outline"
            size="sm"
            onClick={onRefresh}
            disabled={loading}
          >
            <RefreshCw className={loading ? "animate-spin" : ""} />
            刷新探测
          </Button>
        }
      />

      <SettingsSectionBody>
        <SettingsCard>
          <div className="flex items-center justify-between gap-4">
            <div>
              <Label className="text-sm">启用协同 MCP</Label>
              <div className="mt-0.5 text-xs text-muted-foreground">
                开启后，新建的 Claude 会话将加载协同 MCP；当前已运行的会话不受影响。
              </div>
            </div>
            <Switch
              checked={cfg.enabled}
              onCheckedChange={(enabled) => onUpdate({ enabled })}
            />
          </div>

          <div className="space-y-2">
            <Label className="text-sm">默认 Agent</Label>
            <Select
              value={cfg.defaultProvider}
              onChange={(event) =>
                onUpdate({
                  defaultProvider: event.target.value as CollabProviderId
                })
              }
              options={defaultProviderOptions}
              triggerClassName="max-w-[320px]"
            />
          </div>

          <div className="space-y-4 rounded-md border bg-background/60 p-4">
            <div>
              <SettingsCardTitle description="控制新建蜂群 Worker 的工作区隔离、工具权限审批与并发上限。">
                蜂群协同策略
              </SettingsCardTitle>
            </div>

            <div className="grid gap-4 md:grid-cols-2">
              <div className="space-y-2">
                <Label className="text-xs text-muted-foreground">
                  默认工作区隔离
                </Label>
                <Select
                  value={cfg.defaultWorkspaceMode}
                  onChange={(event) =>
                    onUpdate({
                      defaultWorkspaceMode: event.target
                        .value as CollabWorkspaceMode
                    })
                  }
                  options={WORKSPACE_MODE_OPTIONS}
                />
              </div>

              <div className="space-y-2">
                <Label className="text-xs text-muted-foreground">
                  默认权限策略
                </Label>
                <Select
                  value={cfg.defaultPermissionPolicy}
                  onChange={(event) =>
                    onUpdate({
                      defaultPermissionPolicy: event.target
                        .value as CollabPermissionPolicy
                    })
                  }
                  options={PERMISSION_POLICY_OPTIONS}
                />
              </div>
            </div>

            <div className="grid gap-4 sm:grid-cols-2">
              <div className="space-y-2">
                <Label
                  htmlFor="collab-max-workers"
                  className="text-xs text-muted-foreground"
                >
                  最大并发 Worker 数（{MIN_COLLAB_WORKERS}–{MAX_COLLAB_WORKERS}）
                </Label>
                <Input
                  id="collab-max-workers"
                  type="number"
                  min={MIN_COLLAB_WORKERS}
                  max={MAX_COLLAB_WORKERS}
                  value={cfg.maxWorkers}
                  onChange={(event) => {
                    const parsed = Number.parseInt(event.target.value, 10)
                    if (!Number.isNaN(parsed)) {
                      onUpdate({ maxWorkers: clampMaxWorkers(parsed) })
                    }
                  }}
                  className="max-w-[140px] font-mono text-sm"
                />
              </div>

              <div className="space-y-2">
                <Label
                  htmlFor="collab-max-challenge-rounds"
                  className="text-xs text-muted-foreground"
                >
                  最大对抗质询轮次（{MIN_CHALLENGE_ROUNDS}–{MAX_CHALLENGE_ROUNDS}）
                </Label>
                <Input
                  id="collab-max-challenge-rounds"
                  type="number"
                  min={MIN_CHALLENGE_ROUNDS}
                  max={MAX_CHALLENGE_ROUNDS}
                  value={cfg.maxChallengeRounds}
                  onChange={(event) => {
                    const parsed = Number.parseInt(event.target.value, 10)
                    if (!Number.isNaN(parsed)) {
                      onUpdate({
                        maxChallengeRounds: clampMaxChallengeRounds(parsed)
                      })
                    }
                  }}
                  className="max-w-[140px] font-mono text-sm"
                />
              </div>
            </div>
          </div>

          <div className="flex items-center justify-between gap-4 rounded-md border bg-background px-3 py-2">
            <div>
              <Label className="text-sm">默认允许写入</Label>
              <div className="mt-0.5 text-xs text-muted-foreground">
                写入 Worker 仍必须声明责任范围和允许路径；未启用写入时默认仅允许只读分析与评审。
              </div>
            </div>
            <Switch
              checked={cfg.allowWrites}
              onCheckedChange={(allowWrites) => onUpdate({ allowWrites })}
            />
          </div>

          <div className="space-y-2">
            <Label className="text-sm">默认责任范围</Label>
            <Textarea
              value={cfg.defaultResponsibilityScope}
              onChange={(event) =>
                onUpdate({ defaultResponsibilityScope: event.target.value })
              }
              className="min-h-20 text-sm"
            />
          </div>

          <div className="space-y-2">
            <Label className="text-sm">默认允许路径</Label>
            <Textarea
              value={allowedPathsText}
              onChange={(event) =>
                onUpdate({
                  defaultAllowedPaths: event.target.value
                    .split(/\r?\n/)
                    .map((line) => line.trim())
                    .filter(Boolean)
                })
              }
              placeholder="每行一个相对路径，例如 src 或 src-tauri/src/collab"
              className="min-h-20 font-mono text-xs"
              disabled={!cfg.allowWrites}
            />
          </div>
        </SettingsCard>

        <section className="space-y-3">
          <div className="flex items-center justify-between gap-3">
            <div>
              <h3 className="text-sm font-semibold">内置 Agent 探测</h3>
              <p className="mt-0.5 text-xs text-muted-foreground">
                探测本机已安装的 ACP 与 CLI Agent 及其协议能力；ACP Agent 支持实时握手测试。
              </p>
            </div>
            <div className="flex items-center gap-2">
              <Badge variant="outline" className="font-sans">
                已启用 {enabledProviders.length}
              </Badge>
              <Button variant="outline" size="sm" onClick={onResetScopes}>
                <RotateCcw />
                重置职责
              </Button>
            </div>
          </div>

          <div className="overflow-hidden rounded-lg border bg-card">
            {BUILTIN_PROVIDER_METAS.map((meta) => (
              <BuiltInProviderRow
                key={meta.id}
                meta={meta}
                status={providers[meta.id] ?? null}
                checking={checking.has(meta.id)}
                probing={probing.has(meta.id)}
                openingLogin={openingLogin.has(meta.id)}
                enabled={cfg.enabledProviders[meta.id]}
                path={cfg.providerPaths[meta.id] ?? ""}
                responsibilityScope={
                  cfg.providerResponsibilityScopes[meta.id] ?? ""
                }
                onEnabledChange={(enabled) =>
                  onUpdate({
                    enabledProviders: {
                      ...cfg.enabledProviders,
                      [meta.id]: enabled
                    }
                  })
                }
                onPathChange={(path) =>
                  onUpdate({
                    providerPaths: {
                      ...cfg.providerPaths,
                      [meta.id]: path
                    }
                  })
                }
                onResponsibilityScopeChange={(responsibilityScope) =>
                  onUpdate({
                    providerResponsibilityScopes: {
                      ...cfg.providerResponsibilityScopes,
                      [meta.id]: responsibilityScope
                    }
                  })
                }
                onProbeAcp={() => onProbeAcp(meta.id, meta.label)}
                onOpenLogin={() => onOpenLogin(meta.id)}
                onOpenDocs={onOpenDocs}
              />
            ))}
          </div>
        </section>

        <section className="space-y-3">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div>
              <h3 className="text-sm font-semibold">自定义 ACP Agent</h3>
              <p className="mt-0.5 text-xs text-muted-foreground">
                接入任何支持 Agent Client Protocol（ACP）的外部 CLI，并可作为默认 Agent 或蜂群 Worker 调度。
              </p>
            </div>
            <Badge variant="outline" className="font-sans">
              已配置 {cfg.customAcpProviders.length}
            </Badge>
          </div>

          <SettingsCard className="space-y-3 p-4">
            <div className="flex flex-wrap items-center gap-2">
              <Select
                value={selectedPresetId}
                onChange={(event) => onSelectPreset(event.target.value)}
                options={PRESET_SELECT_OPTIONS}
                triggerClassName="min-w-[240px] flex-1"
                aria-label="选择 ACP Agent 预设"
              />
              <Button variant="outline" size="sm" onClick={onAddPreset}>
                <Plus />
                使用预设添加
              </Button>
              <Button variant="secondary" size="sm" onClick={onAddBlankCustom}>
                <Plus />
                添加自定义 ACP
              </Button>
            </div>
            {selectedPreset?.note && (
              <p className="text-xs text-muted-foreground">
                {selectedPreset.note}
              </p>
            )}
          </SettingsCard>

          {cfg.customAcpProviders.length === 0 ? (
            <SettingsEmptyState className="h-28 px-4">
              <p className="text-xs text-muted-foreground">
                暂未添加自定义 ACP Agent，可从上方预设一键添加或手动创建。
              </p>
            </SettingsEmptyState>
          ) : (
            <div className="space-y-3">
              {cfg.customAcpProviders.map((item, index) => (
                <CustomAcpProviderCard
                  key={index}
                  item={item}
                  argsText={argsDrafts[index] ?? item.args.join(" ")}
                  status={providers[item.id] ?? null}
                  checking={checking.has(item.id)}
                  probing={probing.has(item.id)}
                  onChange={(patch, rawArgsText) =>
                    onUpdateCustom(index, patch, rawArgsText)
                  }
                  onProbe={() =>
                    onProbeAcp(item.id.trim(), item.label.trim() || item.id)
                  }
                  onDelete={() => onRemoveCustom(index)}
                />
              ))}
            </div>
          )}
        </section>
      </SettingsSectionBody>

      <SettingsSectionFooter>
        <Button onClick={onSave} disabled={!dirty}>
          <Save />
          保存
        </Button>
        {dirty && <span className="text-xs text-warn">有未保存的修改</span>}
      </SettingsSectionFooter>
    </SettingsSection>
  )
}

function BuiltInProviderRow({
  meta,
  status,
  checking,
  probing,
  openingLogin,
  enabled,
  path,
  responsibilityScope,
  onEnabledChange,
  onPathChange,
  onResponsibilityScopeChange,
  onProbeAcp,
  onOpenLogin,
  onOpenDocs
}: {
  meta: BuiltInProviderMeta
  status: CollabProviderStatus | null
  checking: boolean
  probing: boolean
  openingLogin: boolean
  enabled: boolean
  path: string
  responsibilityScope: string
  onEnabledChange: (enabled: boolean) => void
  onPathChange: (path: string) => void
  onResponsibilityScopeChange: (responsibilityScope: string) => void
  onProbeAcp: () => void
  onOpenLogin: () => void
  onOpenDocs: (docsUrl: string) => void
}) {
  const ready = isStatusReady(status)
  const safeMessage = safeProviderStatusMessage(status)
  const effectiveProtocol = status?.protocol ?? meta.defaultProtocol
  const isAcp = effectiveProtocol === "acp"
  const busy = checking || probing
  const docsUrl = status?.docsUrl
  const permissionCaveat =
    status?.permissionCaveat ?? meta.defaultPermissionCaveat ?? null

  return (
    <div className="space-y-3 border-b px-5 py-4 last:border-b-0">
      <div className="flex flex-wrap items-start gap-3">
        <div className="mt-0.5">
          {busy ? (
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          ) : ready ? (
            <CheckCircle2 className="size-4 text-primary" />
          ) : status ? (
            <XCircle className="size-4 text-muted-foreground" />
          ) : (
            <Circle className="size-4 text-muted-foreground" />
          )}
        </div>

        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm font-semibold">{meta.label}</span>
            <Badge
              variant={isAcp ? "primary" : "secondary"}
              className="font-mono"
            >
              {isAcp ? "ACP" : "CLI"}
            </Badge>
            <Badge
              variant={enabled ? "primary" : "outline"}
              className="font-sans"
            >
              {enabled ? "已启用" : "未启用"}
            </Badge>
            <Badge
              variant={
                ready
                  ? "success"
                  : status?.installed
                    ? "warn"
                    : "outline"
              }
              className="font-sans"
            >
              {busy
                ? "检测中"
                : ready
                  ? "可用"
                  : status?.installed
                    ? "待配置"
                    : status
                      ? "未安装"
                      : "待探测"}
            </Badge>
            {status?.version && (
              <span className="font-mono text-[12px] text-muted-foreground">
                {status.version}
              </span>
            )}
          </div>

          <div className="mt-1 break-all font-mono text-xs text-muted-foreground">
            {status?.path ?? (busy ? "正在探测路径..." : "自动探测路径")}
          </div>

          {safeMessage && (
            <div className="mt-1 text-xs text-muted-foreground">
              {safeMessage}
            </div>
          )}

          {status?.authHint && (
            <div className="mt-1 text-xs text-muted-foreground">
              {status.authHint}
            </div>
          )}

          {permissionCaveat && (
            <div className="mt-1 text-xs text-muted-foreground">
              {permissionCaveat}
            </div>
          )}
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {isAcp && (
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={onProbeAcp}
            >
              {probing ? (
                <Loader2 className="animate-spin" />
              ) : (
                <PlugZap />
              )}
              测试 ACP 握手
            </Button>
          )}
          {meta.id === "antigravity" && (
            <Button
              variant="outline"
              size="sm"
              disabled={openingLogin}
              onClick={onOpenLogin}
            >
              {openingLogin ? (
                <Loader2 className="animate-spin" />
              ) : (
                <Terminal />
              )}
              终端登录
            </Button>
          )}
          <Switch checked={enabled} onCheckedChange={onEnabledChange} />
          <Button
            variant="ghost"
            size="icon"
            className="size-8"
            disabled={!docsUrl}
            onClick={() => docsUrl && onOpenDocs(docsUrl)}
            aria-label="打开官方文档"
            title="打开官方文档"
          >
            <ExternalLink className="size-4" />
          </Button>
        </div>
      </div>

      <div className="grid gap-2 md:grid-cols-[120px_1fr] md:items-center">
        <Label className="text-xs text-muted-foreground">自定义路径</Label>
        <Input
          value={path}
          onChange={(event) => onPathChange(event.target.value)}
          placeholder={status?.path ?? (meta.id === "antigravity" ? "agy" : meta.id)}
          className="font-mono text-xs"
        />
      </div>

      <div className="grid gap-2 md:grid-cols-[120px_1fr] md:items-start">
        <Label className="pt-2 text-xs text-muted-foreground">职责范围</Label>
        <Textarea
          value={responsibilityScope}
          onChange={(event) =>
            onResponsibilityScopeChange(event.target.value)
          }
          className="min-h-16 text-xs"
        />
      </div>

      {status &&
        (status.detectedFlags.length > 0 || status.missingFlags.length > 0) && (
          <div className="flex flex-wrap gap-1.5">
            {status.detectedFlags.map((flag) => (
              <Badge key={`ok-${meta.id}-${flag}`} variant="primary">
                {flag}
              </Badge>
            ))}
            {status.missingFlags.map((flag) => (
              <Badge key={`missing-${meta.id}-${flag}`} variant="warn">
                缺少 {flag}
              </Badge>
            ))}
          </div>
        )}
    </div>
  )
}

function CustomAcpProviderCard({
  item,
  argsText,
  status,
  checking,
  probing,
  onChange,
  onProbe,
  onDelete
}: {
  item: CustomAcpProviderConfig
  argsText: string
  status: CollabProviderStatus | null
  checking: boolean
  probing: boolean
  onChange: (
    patch: Partial<CustomAcpProviderConfig>,
    rawArgsText?: string
  ) => void
  onProbe: () => void
  onDelete: () => void
}) {
  const ready = isStatusReady(status)
  const safeMessage = safeProviderStatusMessage(status)
  const busy = checking || probing
  const canProbe = Boolean(item.id.trim() && item.command.trim()) && !busy

  return (
    <SettingsCard className="space-y-3 p-4">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {busy ? (
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          ) : ready ? (
            <CheckCircle2 className="size-4 text-primary" />
          ) : status ? (
            <XCircle className="size-4 text-muted-foreground" />
          ) : (
            <Circle className="size-4 text-muted-foreground" />
          )}
          <span className="text-sm font-semibold">
            {item.label.trim() || item.id.trim() || "未命名 ACP Agent"}
          </span>
          <Badge variant="primary" className="font-mono">
            ACP
          </Badge>
          <Badge
            variant={
              ready ? "success" : status?.installed ? "warn" : "outline"
            }
            className="font-sans"
          >
            {busy
              ? "检测中"
              : ready
                ? "可用"
                : status?.installed
                  ? "待配置"
                  : status
                    ? "未安装"
                    : "待探测"}
          </Badge>
          {status?.version && (
            <span className="font-mono text-[12px] text-muted-foreground">
              {status.version}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          <Button
            variant="outline"
            size="sm"
            disabled={!canProbe}
            onClick={onProbe}
          >
            {probing ? <Loader2 className="animate-spin" /> : <PlugZap />}
            测试 ACP 握手
          </Button>
          <Switch
            checked={item.enabled}
            onCheckedChange={(enabled) => onChange({ enabled })}
          />
          <Button
            variant="ghost"
            size="icon"
            className="size-8 text-muted-foreground hover:text-destructive"
            onClick={onDelete}
            aria-label="删除自定义 ACP Agent"
            title="删除自定义 ACP Agent"
          >
            <Trash2 className="size-4" />
          </Button>
        </div>
      </div>

      {(status?.path || safeMessage) && (
        <div className="space-y-0.5 text-xs text-muted-foreground">
          {status?.path && (
            <div className="break-all font-mono">{status.path}</div>
          )}
          {safeMessage && <div>{safeMessage}</div>}
        </div>
      )}

      <div className="grid gap-3 md:grid-cols-2">
        <div className="space-y-1.5">
          <Label className="text-xs text-muted-foreground">显示名称</Label>
          <Input
            value={item.label}
            onChange={(event) => onChange({ label: event.target.value })}
            placeholder="例如 Goose (ACP)"
            className="text-xs"
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-muted-foreground">唯一 ID</Label>
          <Input
            value={item.id}
            onChange={(event) => onChange({ id: event.target.value })}
            placeholder="例如 goose"
            className="font-mono text-xs"
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-muted-foreground">启动命令</Label>
          <Input
            value={item.command}
            onChange={(event) => onChange({ command: event.target.value })}
            placeholder="例如 npx 或 goose"
            className="font-mono text-xs"
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-muted-foreground">
            启动参数（空格或换行分隔）
          </Label>
          <Textarea
            rows={1}
            value={argsText}
            onChange={(event) =>
              onChange(
                { args: parseCustomAcpArgs(event.target.value) },
                event.target.value
              )
            }
            placeholder="例如 acp 或 -y @agentclientprotocol/codex-acp"
            className="min-h-9 font-mono text-xs"
          />
        </div>
      </div>

      <div className="space-y-1.5">
        <Label className="text-xs text-muted-foreground">职责范围</Label>
        <Textarea
          value={item.responsibilityScope}
          onChange={(event) =>
            onChange({ responsibilityScope: event.target.value })
          }
          className="min-h-16 text-xs"
        />
      </div>
    </SettingsCard>
  )
}

export function Collaboration() {
  const [cfg, setCfg] = useState<CollabSettings>(() => loadCollabSettings())
  const [dirty, setDirty] = useState(false)
  const [checking, setChecking] = useState<Set<string>>(() => new Set())
  const [probing, setProbing] = useState<Set<string>>(() => new Set())
  const [openingLogin, setOpeningLogin] = useState<Set<string>>(() => new Set())
  const [providers, setProviders] = useState<
    Record<string, CollabProviderStatus>
  >({})
  const [selectedPresetId, setSelectedPresetId] = useState<string>(
    ACP_PROVIDER_PRESETS[0].id
  )
  const [argsDrafts, setArgsDrafts] = useState<Record<number, string>>({})

  const latestCfgRef = useRef(cfg)
  latestCfgRef.current = cfg

  const update = useCallback((patch: Partial<CollabSettings>) => {
    setCfg((cur) => ({ ...cur, ...patch }))
    setDirty(true)
  }, [])

  const refresh = useCallback(async () => {
    const current = latestCfgRef.current
    const overrides = buildOverrides(current)
    const customProviders = current.customAcpProviders.filter(
      (item) => item.id.trim() && item.command.trim()
    )
    const ids: string[] = [
      ...BUILTIN_COLLAB_PROVIDERS,
      ...customProviders.map((item) => item.id.trim())
    ]

    setChecking(new Set(ids))
    await Promise.all(
      ids.map(async (provider) => {
        try {
          const status = await collabDetectProvider(
            provider,
            overrides,
            customProviders
          )
          setProviders((cur) => ({ ...cur, [provider]: status }))
          if (!isStatusReady(status) && status.message) {
            console.error(
              `[collab] provider ${provider} not ready:`,
              status.message
            )
          }
        } catch (error) {
          console.error(`[collab] detect provider ${provider} failed`, error)
        } finally {
          setChecking((cur) => {
            const next = new Set(cur)
            next.delete(provider)
            return next
          })
        }
      })
    )
  }, [])

  useEffect(() => {
    void refresh()
  }, [refresh])

  const handleProbeAcp = useCallback(
    async (providerId: string, label: string) => {
      if (!providerId) return
      const current = latestCfgRef.current
      const overrides = buildOverrides(current)
      const customProviders = current.customAcpProviders.filter(
        (item) => item.id.trim() && item.command.trim()
      )

      setProbing((cur) => new Set(cur).add(providerId))
      try {
        const status = await collabProbeAcpProvider(
          providerId,
          overrides,
          customProviders
        )
        setProviders((cur) => ({ ...cur, [providerId]: status }))
        if (isStatusReady(status)) {
          toast.success(`${label} ACP 握手成功`)
        } else if (status.message) {
          console.error(
            `[collab] ACP handshake not ready for ${providerId}:`,
            status.message
          )
        }
      } catch (error) {
        console.error(`[collab] probe ACP provider ${providerId} failed`, error)
      } finally {
        setProbing((cur) => {
          const next = new Set(cur)
          next.delete(providerId)
          return next
        })
      }
    },
    []
  )

  const handleOpenLogin = useCallback(async (providerId: string) => {
    const current = latestCfgRef.current
    const overrides = buildOverrides(current)
    setOpeningLogin((cur) => new Set(cur).add(providerId))
    try {
      await collabOpenProviderLogin(providerId, overrides)
      toast.success("已打开终端登录窗口")
    } catch (error) {
      console.error(`[collab] open login for ${providerId} failed`, error)
    } finally {
      setOpeningLogin((cur) => {
        const next = new Set(cur)
        next.delete(providerId)
        return next
      })
    }
  }, [])

  const handleOpenDocs = useCallback((docsUrl: string) => {
    openExternal(docsUrl).catch((error) => {
      console.error("[collab] open docs failed", error)
    })
  }, [])

  const handleAddPreset = useCallback(() => {
    const preset =
      ACP_PROVIDER_PRESETS.find((item) => item.id === selectedPresetId) ??
      ACP_PROVIDER_PRESETS[0]
    setCfg((cur) => ({
      ...cur,
      customAcpProviders: [
        ...cur.customAcpProviders,
        createCustomAcpFromPreset(preset, cur.customAcpProviders)
      ]
    }))
    setDirty(true)
  }, [selectedPresetId])

  const handleAddBlankCustom = useCallback(() => {
    setCfg((cur) => ({
      ...cur,
      customAcpProviders: [
        ...cur.customAcpProviders,
        createBlankCustomAcp(cur.customAcpProviders)
      ]
    }))
    setDirty(true)
  }, [])

  const handleUpdateCustom = useCallback(
    (
      index: number,
      patch: Partial<CustomAcpProviderConfig>,
      rawArgsText?: string
    ) => {
      if (rawArgsText !== undefined) {
        setArgsDrafts((cur) => ({ ...cur, [index]: rawArgsText }))
      }
      setCfg((cur) => {
        const prev = cur.customAcpProviders[index]
        if (!prev) return cur
        const updatedItem = { ...prev, ...patch }
        const nextList = cur.customAcpProviders.map((item, i) =>
          i === index ? updatedItem : item
        )
        let nextDefault = cur.defaultProvider
        if (
          patch.id !== undefined &&
          cur.defaultProvider === prev.id &&
          patch.id.trim()
        ) {
          nextDefault = patch.id.trim()
        }
        return {
          ...cur,
          defaultProvider: nextDefault,
          customAcpProviders: nextList
        }
      })
      setDirty(true)
    },
    []
  )

  const handleRemoveCustom = useCallback((index: number) => {
    setArgsDrafts((cur) => {
      const next: Record<number, string> = {}
      for (const [key, value] of Object.entries(cur)) {
        const idx = Number(key)
        if (idx < index) next[idx] = value
        else if (idx > index) next[idx - 1] = value
      }
      return next
    })
    setCfg((cur) => {
      const removed = cur.customAcpProviders[index]
      const nextList = cur.customAcpProviders.filter((_, i) => i !== index)
      const nextDefault =
        removed && cur.defaultProvider === removed.id
          ? DEFAULT_COLLAB_SETTINGS.defaultProvider
          : cur.defaultProvider
      return {
        ...cur,
        defaultProvider: nextDefault,
        customAcpProviders: nextList
      }
    })
    setDirty(true)
  }, [])

  const handleResetScopes = useCallback(() => {
    update({
      providerResponsibilityScopes: {
        ...DEFAULT_COLLAB_SETTINGS.providerResponsibilityScopes
      }
    })
    toast.success("内置 Agent 职责范围已重置为默认")
  }, [update])

  const handleSave = useCallback(() => {
    const validationMessage = validateCollabSettingsForSave(cfg)
    if (validationMessage) {
      toast.warning(validationMessage)
      return
    }
    const sanitized: CollabSettings = {
      ...cfg,
      maxWorkers: clampMaxWorkers(cfg.maxWorkers),
      maxChallengeRounds: clampMaxChallengeRounds(cfg.maxChallengeRounds),
      customAcpProviders: cfg.customAcpProviders.map((item) => ({
        ...item,
        id: item.id.trim(),
        label: item.label.trim() || item.id.trim(),
        command: item.command.trim(),
        args: item.args.map((arg) => arg.trim()).filter(Boolean)
      }))
    }
    saveCollabSettings(sanitized)
    setCfg(sanitized)
    setArgsDrafts({})
    setDirty(false)
    toast.success("协同设置已保存；MCP 注入对新会话生效")
  }, [cfg])

  const viewProps = useMemo<CollaborationViewProps>(
    () => ({
      cfg,
      dirty,
      providers,
      checking,
      probing,
      openingLogin,
      selectedPresetId,
      argsDrafts,
      onUpdate: update,
      onSelectPreset: setSelectedPresetId,
      onAddPreset: handleAddPreset,
      onAddBlankCustom: handleAddBlankCustom,
      onUpdateCustom: handleUpdateCustom,
      onRemoveCustom: handleRemoveCustom,
      onRefresh: refresh,
      onResetScopes: handleResetScopes,
      onProbeAcp: handleProbeAcp,
      onOpenLogin: handleOpenLogin,
      onOpenDocs: handleOpenDocs,
      onSave: handleSave
    }),
    [
      cfg,
      dirty,
      providers,
      checking,
      probing,
      openingLogin,
      selectedPresetId,
      argsDrafts,
      update,
      handleAddPreset,
      handleAddBlankCustom,
      handleUpdateCustom,
      handleRemoveCustom,
      refresh,
      handleResetScopes,
      handleProbeAcp,
      handleOpenLogin,
      handleOpenDocs,
      handleSave
    ]
  )

  return <CollaborationView {...viewProps} />
}

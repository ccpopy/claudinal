import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import {
  AlertCircle,
  Bot,
  CheckCircle2,
  ChevronDown,
  Circle,
  ExternalLink,
  Info,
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
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Select } from "@/components/ui/select"
import { Separator } from "@/components/ui/separator"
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
import { cn } from "@/lib/utils"
import {
  ACP_PROVIDER_PRESETS,
  BUILTIN_COLLAB_PROVIDERS,
  CURRENT_COLLAB_SETTINGS_VERSION,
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
    label: "Antigravity",
    defaultProtocol: "acp",
    defaultPermissionCaveat:
      "Antigravity 的部分内置工具可能不经你确认就直接执行；需要改文件时，建议把工作目录设为「独立副本」。"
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
  { value: "inherit", label: "共享项目目录" },
  { value: "worktree", label: "独立副本（Git Worktree）" }
]

export const PERMISSION_POLICY_OPTIONS: Array<{
  value: CollabPermissionPolicy
  label: string
}> = [
  { value: "follow_session", label: "跟随当前会话（推荐）" },
  { value: "ask_user", label: "每次都问我" },
  { value: "auto_allow", label: "项目内自动允许" },
  { value: "read_only", label: "只读，禁止修改" }
]

const PRESET_SELECT_OPTIONS = ACP_PROVIDER_PRESETS.map((preset) => ({
  value: preset.id,
  label: preset.label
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


type ProviderAvailability = "checking" | "ready" | "needs_setup" | "missing" | "unknown"

function providerAvailability(
  status: CollabProviderStatus | null,
  busy: boolean
): ProviderAvailability {
  if (busy) return "checking"
  if (isStatusReady(status)) return "ready"
  if (status?.installed) return "needs_setup"
  if (status) return "missing"
  return "unknown"
}

const AVAILABILITY_META: Record<
  ProviderAvailability,
  { label: string; variant: "success" | "warn" | "outline" }
> = {
  checking: { label: "检测中", variant: "outline" },
  ready: { label: "可用", variant: "success" },
  needs_setup: { label: "需配置", variant: "warn" },
  missing: { label: "未安装", variant: "outline" },
  unknown: { label: "未检测", variant: "outline" }
}

function AvailabilityIcon({ availability }: { availability: ProviderAvailability }) {
  switch (availability) {
    case "checking":
      return <Loader2 className="size-4 animate-spin text-muted-foreground" />
    case "ready":
      return <CheckCircle2 className="size-4 text-connected" />
    case "needs_setup":
      return <AlertCircle className="size-4 text-warn" />
    case "missing":
      return <XCircle className="size-4 text-muted-foreground/60" />
    default:
      return <Circle className="size-4 text-muted-foreground/60" />
  }
}

/** 行内副标题：可用时展示职责，否则告诉用户下一步该做什么。 */
function providerSummaryLine(
  availability: ProviderAvailability,
  status: CollabProviderStatus | null,
  responsibilityScope: string
): string {
  switch (availability) {
    case "ready":
      return responsibilityScope.trim() || "已就绪"
    case "needs_setup":
      return status?.authHint?.trim() || "已安装，但还需要登录或补充配置，展开查看"
    case "missing":
      return "未在本机找到，安装后点「重新检测」，或展开手动指定路径"
    case "checking":
      return "正在检测…"
    default:
      return "尚未检测"
  }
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
  defaultAdvancedOpen?: boolean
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
  onSave,
  defaultAdvancedOpen = false
}: CollaborationViewProps) {
  const enabledCount = enabledProviderList(cfg).length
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
        description="让 Claude 邀请其他 AI 编程助手一起讨论、分工和互相检查。"
        actions={
          <Button
            variant="outline"
            size="sm"
            onClick={onRefresh}
            disabled={loading}
          >
            <RefreshCw className={loading ? "animate-spin" : ""} />
            重新检测
          </Button>
        }
      />

      <SettingsSectionBody>
        <SettingsCard className="gap-0 space-y-0 p-0">
          <div className="flex items-center justify-between gap-4 px-4 py-3.5">
            <div className="min-w-0">
              <Label htmlFor="collab-enabled" className="text-sm">
                启用协同
              </Label>
              <p className="mt-0.5 text-xs text-muted-foreground">
                对之后新建的会话生效。
              </p>
            </div>
            <Switch
              id="collab-enabled"
              checked={cfg.enabled}
              onCheckedChange={(enabled) => onUpdate({ enabled })}
            />
          </div>

          <Separator />

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5">
            <div className="min-w-0">
              <Label className="text-sm">默认助手</Label>
              <p className="mt-0.5 text-xs text-muted-foreground">
                {cfg.delegateExecution
                  ? "由它负责规划和写代码。"
                  : "没有指定时，Claude 优先请它帮忙。"}
              </p>
            </div>
            <Select
              value={cfg.defaultProvider}
              onChange={(event) =>
                onUpdate({
                  defaultProvider: event.target.value as CollabProviderId
                })
              }
              options={defaultProviderOptions}
              triggerClassName="w-[220px]"
              aria-label="默认助手"
            />
          </div>

          <Separator />

          <div className="flex items-center justify-between gap-4 px-4 py-3.5">
            <div className="min-w-0">
              <Label htmlFor="collab-delegate" className="text-sm">
                Claude 只做调度
              </Label>
              <p className="mt-0.5 text-xs text-muted-foreground">
                规划和写代码交给默认助手，Claude 只负责派活、检查和合并。
              </p>
            </div>
            <Switch
              id="collab-delegate"
              checked={cfg.delegateExecution}
              onCheckedChange={(delegateExecution) =>
                onUpdate({ delegateExecution })
              }
            />
          </div>

          <Separator />

          <AdvancedPolicy
            cfg={cfg}
            onUpdate={onUpdate}
            defaultOpen={defaultAdvancedOpen}
          />
        </SettingsCard>

        <section className="space-y-3">
          <div className="flex items-end justify-between gap-3">
            <div>
              <h3 className="text-sm font-semibold">可用助手</h3>
              <p className="mt-0.5 text-xs text-muted-foreground">
                打开开关的助手可以被邀请参与协同，已启用 {enabledCount} 个。
              </p>
            </div>
            <Button
              variant="ghost"
              size="sm"
              className="text-muted-foreground"
              onClick={onResetScopes}
            >
              <RotateCcw />
              恢复默认职责
            </Button>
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
            {cfg.customAcpProviders.map((item, index) => (
              <CustomAcpProviderRow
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

          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-dashed px-3 py-2.5">
            <span className="text-xs text-muted-foreground">
              添加其他 ACP 助手
            </span>
            <Select
              value={selectedPresetId}
              onChange={(event) => onSelectPreset(event.target.value)}
              options={PRESET_SELECT_OPTIONS}
              triggerClassName="h-8 w-[180px] text-xs"
              aria-label="选择 ACP 助手预设"
            />
            <Button variant="outline" size="sm" onClick={onAddPreset}>
              <Plus />
              添加
            </Button>
            <Button
              variant="ghost"
              size="sm"
              className="text-muted-foreground"
              onClick={onAddBlankCustom}
            >
              手动配置
            </Button>
            {selectedPreset?.note && (
              <p className="basis-full text-xs text-muted-foreground">
                {selectedPreset.note}
              </p>
            )}
          </div>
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

function AdvancedPolicy({
  cfg,
  onUpdate,
  defaultOpen = false
}: {
  cfg: CollabSettings
  onUpdate: (patch: Partial<CollabSettings>) => void
  defaultOpen?: boolean
}) {
  const [open, setOpen] = useState(defaultOpen)
  const allowedPathsText = cfg.defaultAllowedPaths.join("\n")
  const isFollowSession = cfg.defaultPermissionPolicy === "follow_session"
  const isReadOnly = cfg.defaultPermissionPolicy === "read_only"
  const showManualAllowWrites = !isFollowSession && !isReadOnly
  const showAllowedPaths = isFollowSession || (!isReadOnly && cfg.allowWrites)
  const policySummary = isFollowSession
    ? "跟随会话权限"
    : isReadOnly || !cfg.allowWrites
      ? "只读"
      : "允许修改文件"

  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="flex w-full items-center justify-between gap-3 px-4 py-3 text-left text-sm transition-colors hover:bg-accent/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
        >
          <span>
            高级选项
            <span className="ml-2 text-xs text-muted-foreground">
              {policySummary} ·{" "}
              {cfg.defaultWorkspaceMode === "worktree" ? "独立副本" : "共享目录"} ·
              最多 {cfg.maxWorkers} 个同时运行
            </span>
          </span>
          <ChevronDown
            className={cn(
              "size-4 shrink-0 text-muted-foreground transition-transform",
              open && "rotate-180"
            )}
          />
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent>
        <div className="grid gap-4 border-t bg-muted/20 px-4 py-4 md:grid-cols-2">
          <Field label="工作目录" hint="改文件的任务建议用独立副本，互不干扰。">
            <Select
              value={cfg.defaultWorkspaceMode}
              onChange={(event) =>
                onUpdate({
                  defaultWorkspaceMode: event.target.value as CollabWorkspaceMode
                })
              }
              options={WORKSPACE_MODE_OPTIONS}
              aria-label="工作目录"
            />
          </Field>

          <Field
            label="操作确认"
            hint={
              isFollowSession
                ? "全权限或自动编辑会话下，助手可直接修改代码；规划模式下自动只读。"
                : "助手要执行命令或改文件时怎么处理。"
            }
          >
            <Select
              value={cfg.defaultPermissionPolicy}
              onChange={(event) =>
                onUpdate({
                  defaultPermissionPolicy: event.target
                    .value as CollabPermissionPolicy
                })
              }
              options={PERMISSION_POLICY_OPTIONS}
              aria-label="操作确认"
            />
          </Field>

          <Field
            label="同时运行的助手"
            htmlFor="collab-max-workers"
            hint={`${MIN_COLLAB_WORKERS}–${MAX_COLLAB_WORKERS} 个`}
          >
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
              className="max-w-[120px] text-sm tabular-nums"
            />
          </Field>

          <Field
            label="互相质疑的轮数"
            htmlFor="collab-max-challenge-rounds"
            hint={`助手之间反驳复核的上限，${MIN_CHALLENGE_ROUNDS}–${MAX_CHALLENGE_ROUNDS} 轮`}
          >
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
              className="max-w-[120px] text-sm tabular-nums"
            />
          </Field>

          {showManualAllowWrites && (
            <div className="flex items-center justify-between gap-4 rounded-md border bg-background px-3 py-2.5 md:col-span-2">
              <div className="min-w-0">
                <Label htmlFor="collab-allow-writes" className="text-sm">
                  允许助手修改文件
                </Label>
                <p className="mt-0.5 text-xs text-muted-foreground">
                  关闭时助手只能阅读和给建议。
                </p>
              </div>
              <Switch
                id="collab-allow-writes"
                checked={cfg.allowWrites}
                onCheckedChange={(allowWrites) => onUpdate({ allowWrites })}
              />
            </div>
          )}

          {showAllowedPaths && (
            <Field
              label="允许修改的目录"
              htmlFor="collab-allowed-paths"
              hint="每行一个，相对项目根目录；留空表示不限制。"
              className="md:col-span-2"
            >
              <Textarea
                id="collab-allowed-paths"
                value={allowedPathsText}
                onChange={(event) =>
                  onUpdate({
                    defaultAllowedPaths: event.target.value.split(/\r?\n/)
                  })
                }
                placeholder={"src\nsrc-tauri/src"}
                className="min-h-16 font-mono text-xs"
              />
            </Field>
          )}

          <Field
            label="新助手的默认职责"
            htmlFor="collab-default-scope"
            className="md:col-span-2"
          >
            <Textarea
              id="collab-default-scope"
              value={cfg.defaultResponsibilityScope}
              onChange={(event) =>
                onUpdate({ defaultResponsibilityScope: event.target.value })
              }
              className="min-h-14 text-sm"
            />
          </Field>
        </div>
      </CollapsibleContent>
    </Collapsible>
  )
}

function Field({
  label,
  hint,
  htmlFor,
  className,
  children
}: {
  label: string
  hint?: string
  htmlFor?: string
  className?: string
  children: React.ReactNode
}) {
  return (
    <div className={cn("space-y-1.5", className)}>
      <Label htmlFor={htmlFor} className="text-xs font-medium">
        {label}
      </Label>
      {children}
      {hint && <p className="text-[11px] text-muted-foreground">{hint}</p>}
    </div>
  )
}

/** 一行摘要 + 可展开详情，内置与自定义助手共用。 */
function ProviderRowShell({
  name,
  tag,
  availability,
  version,
  summary,
  enabled,
  onEnabledChange,
  defaultOpen,
  children
}: {
  name: string
  tag?: string
  availability: ProviderAvailability
  version?: string | null
  summary: string
  enabled: boolean
  onEnabledChange: (enabled: boolean) => void
  defaultOpen: boolean
  children: React.ReactNode
}) {
  const [open, setOpen] = useState(defaultOpen)
  const meta = AVAILABILITY_META[availability]

  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className="border-b last:border-b-0"
    >
      <div className="flex items-center gap-3 px-4 py-3">
        <AvailabilityIcon availability={availability} />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="text-sm font-medium">{name}</span>
            {tag && (
              <span className="text-[11px] text-muted-foreground">{tag}</span>
            )}
            <Badge variant={meta.variant} className="font-sans">
              {meta.label}
            </Badge>
            {version && (
              <span className="font-mono text-[11px] text-muted-foreground">
                {version}
              </span>
            )}
          </div>
          <p
            className="mt-0.5 truncate text-xs text-muted-foreground"
            title={summary}
          >
            {summary}
          </p>
        </div>
        <Switch
          checked={enabled}
          onCheckedChange={onEnabledChange}
          aria-label={`启用 ${name}`}
        />
        <CollapsibleTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            className="size-8 text-muted-foreground"
            aria-label={open ? `收起 ${name} 设置` : `展开 ${name} 设置`}
          >
            <ChevronDown
              className={cn(
                "size-4 transition-transform",
                open && "rotate-180"
              )}
            />
          </Button>
        </CollapsibleTrigger>
      </div>
      <CollapsibleContent>
        <div className="space-y-3 px-4 pb-4 pl-11">{children}</div>
      </CollapsibleContent>
    </Collapsible>
  )
}

function DetailNote({ children }: { children: React.ReactNode }) {
  return (
    <p className="flex items-start gap-1.5 text-xs text-muted-foreground">
      <Info className="mt-0.5 size-3.5 shrink-0" />
      <span>{children}</span>
    </p>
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
  const busy = checking || probing
  const availability = providerAvailability(status, busy)
  const isAcp = (status?.protocol ?? meta.defaultProtocol) === "acp"
  const docsUrl = status?.docsUrl
  const permissionCaveat =
    status?.permissionCaveat ?? meta.defaultPermissionCaveat ?? null
  const missingFlags = status?.missingFlags ?? []

  return (
    <ProviderRowShell
      name={meta.label}
      availability={availability}
      version={status?.version}
      summary={providerSummaryLine(availability, status, responsibilityScope)}
      enabled={enabled}
      onEnabledChange={onEnabledChange}
      defaultOpen={availability === "needs_setup"}
    >
      <Field label="职责" hint="告诉 Claude 这个助手擅长做什么。">
        <Textarea
          value={responsibilityScope}
          onChange={(event) => onResponsibilityScopeChange(event.target.value)}
          className="min-h-14 text-sm"
          aria-label={`${meta.label} 职责`}
        />
      </Field>

      <Field label="程序路径" hint="留空则自动查找。">
        <Input
          value={path}
          onChange={(event) => onPathChange(event.target.value)}
          placeholder={status?.path ?? (meta.id === "antigravity" ? "agy" : meta.id)}
          className="font-mono text-xs"
          aria-label={`${meta.label} 程序路径`}
        />
      </Field>

      {missingFlags.length > 0 && (
        <DetailNote>
          当前版本缺少协同需要的参数（{missingFlags.join("、")}），请升级后重新检测。
        </DetailNote>
      )}
      {permissionCaveat && <DetailNote>{permissionCaveat}</DetailNote>}

      <div className="flex flex-wrap items-center gap-1.5">
        {isAcp && (
          <Button variant="outline" size="sm" disabled={busy} onClick={onProbeAcp}>
            {probing ? <Loader2 className="animate-spin" /> : <PlugZap />}
            测试连接
          </Button>
        )}
        {meta.id === "antigravity" && (
          <Button
            variant="outline"
            size="sm"
            disabled={openingLogin}
            onClick={onOpenLogin}
          >
            {openingLogin ? <Loader2 className="animate-spin" /> : <Terminal />}
            登录
          </Button>
        )}
        {docsUrl && (
          <Button
            variant="ghost"
            size="sm"
            className="text-muted-foreground"
            onClick={() => onOpenDocs(docsUrl)}
          >
            <ExternalLink />
            文档
          </Button>
        )}
      </div>
    </ProviderRowShell>
  )
}

function CustomAcpProviderRow({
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
  const busy = checking || probing
  const availability = providerAvailability(status, busy)
  const canProbe = Boolean(item.id.trim() && item.command.trim()) && !busy
  const name = item.label.trim() || item.id.trim() || "未命名助手"
  const summary = item.command.trim()
    ? providerSummaryLine(availability, status, item.responsibilityScope)
    : "还没有填写启动命令，展开完成配置"

  return (
    <ProviderRowShell
      name={name}
      tag="ACP"
      availability={availability}
      version={status?.version}
      summary={summary}
      enabled={item.enabled}
      onEnabledChange={(enabled) => onChange({ enabled })}
      defaultOpen={!item.command.trim()}
    >
      <div className="grid gap-3 md:grid-cols-2">
        <Field label="显示名称">
          <Input
            value={item.label}
            onChange={(event) => onChange({ label: event.target.value })}
            placeholder="例如 Goose"
            className="text-sm"
          />
        </Field>
        <Field label="ID" hint="在对话中用于指代它，不能重复。">
          <Input
            value={item.id}
            onChange={(event) => onChange({ id: event.target.value })}
            placeholder="例如 goose"
            className="font-mono text-xs"
          />
        </Field>
        <Field label="启动命令">
          <Input
            value={item.command}
            onChange={(event) => onChange({ command: event.target.value })}
            placeholder="例如 npx 或 goose"
            className="font-mono text-xs"
          />
        </Field>
        <Field label="启动参数" hint="空格或换行分隔。">
          <Input
            value={argsText}
            onChange={(event) =>
              onChange(
                { args: parseCustomAcpArgs(event.target.value) },
                event.target.value
              )
            }
            placeholder="例如 acp"
            className="font-mono text-xs"
          />
        </Field>
      </div>

      <Field label="职责">
        <Textarea
          value={item.responsibilityScope}
          onChange={(event) =>
            onChange({ responsibilityScope: event.target.value })
          }
          className="min-h-14 text-sm"
        />
      </Field>

      <div className="flex flex-wrap items-center gap-1.5">
        <Button variant="outline" size="sm" disabled={!canProbe} onClick={onProbe}>
          {probing ? <Loader2 className="animate-spin" /> : <PlugZap />}
          测试连接
        </Button>
        <Button
          variant="ghost"
          size="sm"
          className="ml-auto text-muted-foreground hover:text-destructive"
          onClick={onDelete}
        >
          <Trash2 />
          移除
        </Button>
      </div>
    </ProviderRowShell>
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
          toast.success(`${label} 连接正常`)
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
      toast.success("已打开登录窗口，请在终端里完成登录")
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
    toast.success("已恢复默认职责")
  }, [update])

  const handleSave = useCallback(() => {
    const validationMessage = validateCollabSettingsForSave(cfg)
    if (validationMessage) {
      toast.warning(validationMessage)
      return
    }
    const sanitized: CollabSettings = {
      ...cfg,
      settingsVersion: CURRENT_COLLAB_SETTINGS_VERSION,
      defaultAllowedPaths: cfg.defaultAllowedPaths.map((line) => line.trim()).filter(Boolean),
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
    toast.success("已保存，新建会话后生效")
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

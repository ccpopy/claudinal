import { useCallback, useId, useRef, useState } from "react"
import { Check, ChevronDown, Search } from "lucide-react"
import { Popover } from "radix-ui"
import { toast } from "sonner"
import { Switch } from "@/components/ui/switch"
import { cn } from "@/lib/utils"
import { fastModeStatusText, ultracodeStatusText } from "@/lib/composerCapabilities"
import {
  BUILTIN_MODELS, EMPTY_COMPOSER_PREFS, OPENAI_EFFORT_LEVELS, PERSISTED_EFFORTS,
  buildEffortOrder, composerModelKey, effortLabel, effortLevelsForModel, effortSource,
  modelDisplayLabel, parseAutoCompactWindow, resolveComposerModelDefaults, syncEffortToGlobal,
  type AutoCompactWindow, type ComposerFeatureCapabilities, type ComposerModelCapabilities,
  type ComposerPrefs, type ComposerRuntimeConfig
} from "@/lib/composerPrefs"

interface Props {
  model: string
  effort: string
  onChange: (next: Partial<ComposerPrefs>) => void
  ultracode?: boolean
  enableWorkflows?: boolean
  fastMode?: boolean
  autoCompactWindow?: AutoCompactWindow
  canonicalModels?: Readonly<Record<string, string>>
  modelCapabilities?: Readonly<Record<string, ComposerModelCapabilities>>
  actualConfig?: ComposerRuntimeConfig | null
  actualProviderLabel?: string
  featureCapabilities?: ComposerFeatureCapabilities
  configurationPending?: boolean
  modelOptions?: Array<{ value: string; label?: string }>
  restrictModelOptions?: boolean
  availableEffortLevels?: string[]
  openaiCompatibleProvider?: boolean
  disabled?: boolean
  globalDefault?: ComposerPrefs
  sessionPrefs?: ComposerPrefs | null
}

const shortEffort: Record<string, string> = {
  "": "自动", none: "关闭", minimal: "极低", low: "低", medium: "中", high: "高", xhigh: "超高", max: "最高"
}
const effortName = (level: string) => shortEffort[level] ?? effortLabel(level)
const row = "flex min-h-8 items-center justify-between gap-2"
const note = "text-xs leading-relaxed text-muted-foreground"

export function ModelEffortPicker({
  model, effort, onChange, ultracode = false, enableWorkflows, fastMode = false, autoCompactWindow,
  canonicalModels, modelCapabilities, actualConfig, actualProviderLabel, featureCapabilities = {},
  configurationPending = false, modelOptions, restrictModelOptions = false, availableEffortLevels,
  openaiCompatibleProvider = false, disabled, globalDefault = EMPTY_COMPOSER_PREFS, sessionPrefs
}: Props) {
  const id = useId()
  const [query, setQuery] = useState("")
  const [persisting, setPersisting] = useState(false)
  const menu = useRef<HTMLDivElement>(null)
  const revealSelected = useCallback((option: HTMLLabelElement | null) => {
    if (!query) option?.scrollIntoView({ block: "nearest" })
  }, [query])
  const canonical = composerModelKey(model, canonicalModels)
  const capability = modelCapabilities?.[model] ?? modelCapabilities?.[canonical]
  const defaults = resolveComposerModelDefaults(globalDefault, model, {
    canonicalModels, flagSettings: actualConfig?.flagSettings, policySettings: actualConfig?.policySettings
  })
  const levels = openaiCompatibleProvider
    ? ["", ...OPENAI_EFFORT_LEVELS]
    : effortLevelsForModel(buildEffortOrder(availableEffortLevels ?? []), capability, defaults.maxEffortLevel)
  const requested = openaiCompatibleProvider && effort === "max" ? "xhigh" : effort
  const actual = configurationPending || openaiCompatibleProvider ? undefined : actualConfig?.effort
  const locked = !openaiCompatibleProvider && defaults.lockedEffortLevel
  const mismatch = !!requested && !!actual && requested !== actual
  const selected = locked ? actual || locked : mismatch ? actual : requested
  const supported = levels.length > 0
  const source = effortSource(requested, sessionPrefs ?? null, globalDefault, model, canonicalModels)
  const choices = new Map<string, string>([["", "默认"]])
  const options = modelOptions && (restrictModelOptions || modelCapabilities || modelOptions.length)
    ? modelOptions : BUILTIN_MODELS
  for (const option of options) {
    const value = option.value.trim()
    if (value) choices.set(value, option.label?.trim() || value)
  }
  if (model && !choices.has(model) && !restrictModelOptions) choices.set(model, modelDisplayLabel(model))
  const label = choices.get(model) ?? modelDisplayLabel(model)
  const search = choices.size > 10
  const filtered = [...choices].filter(([value, name]) => !search || [value, name, canonicalModels?.[value]]
    .some((part) => part?.toLowerCase().includes(query.trim().toLowerCase())))
  const fastAllowed = featureCapabilities.fastMode && capability?.supportsFastMode !== false
  const fastHint = !featureCapabilities.fastMode ? featureCapabilities.fastModeReason
    : !fastAllowed ? "该模型不支持快速模式"
    : fastModeStatusText(fastMode, actualConfig, configurationPending && fastMode)
  const ultraHint = !featureCapabilities.independentUltracode ? featureCapabilities.ultracodeReason
    : ultracodeStatusText(ultracode, actualConfig, configurationPending && ultracode)
  const fastRejected = fastMode && (!fastAllowed || (actualConfig?.fastModeState === "off" && actualConfig.fastModeDisabledReason !== "pending"))
  const ultraRejected = ultracode && (!featureCapabilities.independentUltracode || actualConfig?.ultracode === false)
  const featureWarning = !openaiCompatibleProvider && !configurationPending && ((fastRejected && fastHint) || (ultraRejected && ultraHint))
  const trigger = [label, supported && selected && effortName(selected), ultracode && "Ultracode", fastMode && "Fast"].filter(Boolean).join(" · ")
  const actualLabel = [actualProviderLabel, actualConfig?.model, actualConfig?.effort && effortLabel(actualConfig.effort),
    actualConfig?.ultracode && "Ultracode", actualConfig?.fastModeState === "on" && "Fast",
    actualConfig?.fastModeState === "cooldown" && "Fast 冷却中"].filter(Boolean).join(" · ")
  const title = [configurationPending && "下次发送生效", actualLabel && `当前运行：${actualLabel}`,
    source === "session" && "本次会话设置", featureWarning].filter(Boolean).join("\n")
  const canSave = supported && !locked && !mismatch && PERSISTED_EFFORTS.has(selected)
    && /^claude-[^\s]+$/.test(canonical) && !restrictModelOptions
  const saved = globalDefault.settingsSources?.find((layer) => layer.source === "userSettings")
    ?.settings.modelSettings?.[canonical]?.effortLevel === selected
  const saveDefault = async () => {
    setPersisting(true)
    try {
      if (await syncEffortToGlobal(selected, canonical)) toast.success(`已保存 ${label} 的默认思考强度`)
      else toast.error("无法保存此模型的思考强度")
    } catch (error) {
      toast.error(`保存失败：${String(error)}`)
    } finally {
      setPersisting(false)
    }
  }

  return <Popover.Root onOpenChange={() => setQuery("")}>
    <Popover.Trigger asChild>
      <button type="button" disabled={disabled} aria-label={`模型与思考强度，${trigger}`} title={title || "模型与思考强度"}
        className="inline-flex h-7 min-w-0 max-w-[min(18rem,35vw)] items-center gap-1 rounded-full px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50">
        <span className="truncate">{trigger}</span>
        {(configurationPending || featureWarning) && <span aria-hidden className={cn("size-1.5 shrink-0 rounded-full", configurationPending ? "bg-primary" : "bg-warn")} />}
        <ChevronDown className="size-3 shrink-0 opacity-60" />
      </button>
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Content ref={menu} aria-label="模型与思考强度" align="end" side="top" sideOffset={8} collisionPadding={12}
        onOpenAutoFocus={(event) => {
          const target = menu.current?.querySelector<HTMLInputElement>('input[type="search"], input[name$="-model"]:checked')
          if (target) { event.preventDefault(); target.focus() }
        }}
        className="z-50 max-h-[var(--radix-popover-content-available-height)] w-[20rem] max-w-[calc(100vw-24px)] overflow-y-auto rounded-2xl border bg-popover p-2 text-[13px] text-popover-foreground shadow-lg scrollbar-thin">
        {configurationPending && <div className={cn(note, "px-2 pb-1")} role="status" title={actualLabel}>下次发送生效</div>}
        <fieldset className="min-w-0">
          <legend className="sr-only">模型</legend>
          {search && <label className="mb-1 flex items-center gap-2 rounded-lg bg-muted px-2">
            <Search className="size-3.5 text-muted-foreground" />
            <input type="search" aria-label="搜索模型" placeholder="搜索模型" value={query} onChange={(e) => setQuery(e.target.value)}
              className="h-8 w-full bg-transparent outline-none" />
          </label>}
          <div className={cn("grid gap-0.5 overflow-y-auto scrollbar-thin", search ? "max-h-52" : options === BUILTIN_MODELS && "grid-cols-2")}>
            {filtered.map(([value, name]) => <label key={value} ref={search && value === model ? revealSelected : undefined}
              title={canonicalModels?.[value] || value}
              className={cn("relative flex h-8 min-w-0 cursor-pointer items-center justify-between gap-1 rounded-lg px-2 hover:bg-accent has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-inset has-[:focus-visible]:ring-ring",
                value === model && "bg-primary/10 font-medium text-primary")}>
              <input className="sr-only" type="radio" name={`${id}-model`} value={value} checked={value === model} onChange={() => onChange({ model: value })} />
              <span className="truncate">{name}</span>
              {value === model && <Check aria-hidden className="size-3.5 shrink-0" />}
            </label>)}
            {!filtered.length && <span className={cn(note, "p-2")} role="status">没有匹配的模型</span>}
          </div>
        </fieldset>
        {supported && <fieldset className="mx-1 mt-2 min-w-0 border-t px-1 pb-1 pt-2">
          <legend className="sr-only">思考强度</legend>
          <div className="mb-1.5 flex items-center justify-between text-xs text-muted-foreground">
            <span aria-hidden>思考强度</span>
            <span>{locked ? "组织已锁定" : selected === "max" ? "仅本会话" : defaults.maxEffortLevel && defaults.maxEffortLevel !== "max"
              ? `上限 · ${effortName(defaults.maxEffortLevel)}` : !requested && actual ? `当前 · ${effortName(actual)}` : null}</span>
          </div>
          <div className="flex flex-wrap gap-0.5 rounded-lg bg-muted p-0.5">
            {levels.map((level) => <label key={level} title={effortLabel(level)}
              className={cn("flex h-7 min-w-9 flex-1 items-center justify-center whitespace-nowrap rounded-md px-1 text-xs has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-ring",
                locked ? "cursor-default" : "cursor-pointer hover:text-foreground",
                level === selected ? "bg-background font-medium text-primary shadow-xs" : "text-muted-foreground")}>
              <input className="sr-only" type="radio" name={`${id}-effort`} value={level} disabled={!!locked} checked={level === selected}
                onChange={() => onChange({ effort: level })} />
              {effortName(level)}
            </label>)}
          </div>
          {mismatch && !locked && <div role="status" className={cn(note, "pt-1")}>已选{effortName(requested)}，实际使用{effortName(actual)}</div>}
        </fieldset>}
        {!supported && <div className={cn(note, "px-2 pt-2")}>该模型不支持调整思考强度</div>}
        {!openaiCompatibleProvider && <details className="group mt-1 border-t px-2">
          <summary className="flex h-8 cursor-pointer list-none items-center justify-between gap-2 text-xs text-muted-foreground hover:text-foreground">
            高级选项
            <span className="ml-auto truncate text-warn">{featureWarning ? "部分设置未生效" : null}</span>
            <ChevronDown className="size-3.5 transition-transform group-open:rotate-180" />
          </summary>
          <div className="space-y-1 pb-1">
            <div className={row}>
              <label htmlFor={`${id}-ultra`}>Ultracode</label>
              <Switch id={`${id}-ultra`} checked={ultracode} disabled={!featureCapabilities.independentUltracode && !ultracode}
                onCheckedChange={(value) => onChange({ ultracode: value })} />
            </div>
            {ultraHint && <div className={note}>{ultraHint}</div>}
            <label className={row}>动态工作流
              <select aria-label="动态工作流" className="h-7 rounded-md border bg-background px-1 text-xs" disabled={!featureCapabilities.independentUltracode}
                value={enableWorkflows === undefined ? "" : String(enableWorkflows)}
                onChange={(e) => onChange({ enableWorkflows: e.target.value === "" ? undefined : e.target.value === "true" })}>
                <option value="">跟随 CLI</option><option value="true">开启</option><option value="false">关闭</option>
              </select>
            </label>
            <div className={row}>
              <label htmlFor={`${id}-fast`}>快速模式 <span className={note}>可能额外计费</span></label>
              <Switch id={`${id}-fast`} checked={fastMode} disabled={!fastAllowed && !fastMode}
                onCheckedChange={(value) => onChange({ fastMode: value })} />
            </div>
            {fastHint && <div className={note}>{fastHint}</div>}
            <label className={row}>自动压缩窗口
              <input key={`${model}:${autoCompactWindow}`} aria-label="自动压缩窗口（token）" title="自动或 100000–1000000 token"
                className="h-7 w-28 rounded-md border bg-background px-2 text-right text-xs" disabled={!featureCapabilities.autoCompactWindow}
                defaultValue={autoCompactWindow === "auto" ? "" : autoCompactWindow} placeholder="自动" inputMode="numeric"
                onKeyDown={(e) => {
                  if (e.key === "Enter") { e.preventDefault(); e.currentTarget.blur() }
                  if (e.key === "Escape") { e.preventDefault(); e.currentTarget.value = e.currentTarget.defaultValue; e.currentTarget.blur() }
                }}
                onBlur={(e) => {
                  const raw = e.target.value.trim()
                  const value = parseAutoCompactWindow(!raw || raw === "auto" ? "auto" : Number(raw))
                  if (value === undefined) {
                    e.target.value = e.target.defaultValue
                    toast.error("请输入 100000–1000000 token，留空为自动")
                  } else if (value !== (autoCompactWindow ?? "auto")) onChange({ autoCompactWindow: value })
                }} />
            </label>
            {!featureCapabilities.autoCompactWindow && featureCapabilities.autoCompactWindowReason && <div className={note}>{featureCapabilities.autoCompactWindowReason}</div>}
            {canSave && <button type="button" className="mt-1 w-full rounded-lg border px-2 py-1.5 text-xs hover:bg-accent disabled:text-muted-foreground"
              disabled={persisting || saved} onClick={saveDefault}>
              {persisting ? "保存中…" : saved ? "已设为模型默认" : `将「${effortName(selected)}」设为模型默认`}
            </button>}
          </div>
        </details>}
      </Popover.Content>
    </Popover.Portal>
  </Popover.Root>
}

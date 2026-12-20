import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import {
  ArrowLeft,
  Download,
  ExternalLink,
  Eye,
  EyeOff,
  Key,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  Trash2
} from "lucide-react"
import { toast } from "sonner"
import { Badge } from "@/components/ui/badge"
import { confirm } from "@tauri-apps/plugin-dialog"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Select } from "@/components/ui/select"
import { Textarea } from "@/components/ui/textarea"
import { cn } from "@/lib/utils"
import {
  claudeSettingsPath,
  fetchProviderModels,
  openPath
} from "@/lib/ipc"
import {
  buildClaudeRuntimeSettingsPreview,
  createThirdPartyApiProvider,
  deleteProviderApiKey,
  loadThirdPartyApiStore,
  loadThirdPartyApiStoreAsync,
  saveThirdPartyApiStore,
  maskSecret,
  OFFICIAL_PROVIDER_ID,
  providerModelInputOptions,
  saveThirdPartyApiStoreAsync,
  trimApiUrl,
  type ModelMapping,
  type ModelSupports1mMapping,
  type ProviderAuthField,
  type ProviderInputFormat,
  thirdPartyApiRequiresLocalProxy,
  thirdPartyApiUsesLocalProxy,
  type ThirdPartyApiProvider,
  type ThirdPartyApiStore
} from "@/lib/thirdPartyApi"
import { subscribeSettingsBus } from "@/lib/settingsBus"
import { buildProxyEnv, loadProxyAsync } from "@/lib/proxy"
import {
  SettingsCallout,
  SettingsCard,
  SettingsCardTitle,
  SettingsEmptyState,
  SettingsHint
} from "./layout"

interface ProviderEditorState {
  mode: "new" | "edit"
  originalId: string | null
  provider: ThirdPartyApiProvider
}

const INPUT_FORMAT_OPTIONS: Array<{ value: ProviderInputFormat; label: string }> = [
  { value: "anthropic", label: "Anthropic Messages" },
  { value: "openai-chat-completions", label: "OpenAI Chat Completions" }
]

const AUTH_FIELD_OPTIONS: Array<{ value: ProviderAuthField; label: string }> = [
  { value: "ANTHROPIC_AUTH_TOKEN", label: "ANTHROPIC_AUTH_TOKEN（默认）" },
  { value: "ANTHROPIC_API_KEY", label: "ANTHROPIC_API_KEY" }
]

type ModelRoleRow = {
  role: string
  label: string
  modelKey: "sonnetModel" | "opusModel" | "fableModel" | "haikuModel"
  supports1mKey?: keyof ModelSupports1mMapping
}

const MODEL_ROLE_ROWS: ModelRoleRow[] = [
  {
    role: "sonnet",
    label: "Sonnet",
    modelKey: "sonnetModel",
    supports1mKey: "sonnet"
  },
  {
    role: "opus",
    label: "Opus",
    modelKey: "opusModel",
    supports1mKey: "opus"
  },
  {
    role: "fable",
    label: "Fable",
    modelKey: "fableModel",
    supports1mKey: "fable"
  },
  {
    role: "haiku",
    label: "Haiku",
    modelKey: "haikuModel"
  }
]

const ANTHROPIC_DOC_URL = "https://docs.anthropic.com"
const ANTHROPIC_API_BASE_URL = "https://api.anthropic.com"
const OPENAI_API_BASE_URL = "https://api.openai.com/v1"

function requestUrlPlaceholder(
  inputFormat: ProviderInputFormat,
  useFullUrl: boolean
) {
  if (inputFormat === "anthropic") {
    void useFullUrl
    return ANTHROPIC_API_BASE_URL
  }
  return useFullUrl
    ? `${OPENAI_API_BASE_URL}/chat/completions`
    : OPENAI_API_BASE_URL
}

function localProxyRequirementText(provider: ThirdPartyApiProvider): string | null {
  if (provider.inputFormat === "openai-chat-completions") {
    return "OpenAI Chat Completions 需要转换 Claude Messages 请求，必须通过 Claudinal 本地转发代理。"
  }
  if (provider.useFullUrl) {
    return "完整端点 URL 需要由 Claudinal 本地转发代理固定请求路径。"
  }
  if (!provider.cacheHitOptimizationEnabled && provider.cchRewriteEnabled) {
    return "CCH 重算需要改写请求体，必须通过 Claudinal 本地转发代理。"
  }
  if (provider.context1mBetaEnabled) {
    return "注入 1M 上下文标志需要在转发时补 anthropic-beta 头，必须通过 Claudinal 本地转发代理。"
  }
  return null
}

function isValidCchSeed(value: string): boolean {
  const seed = value.trim()
  if (!seed) return false
  if (/^0x[0-9a-fA-F]{1,16}$/.test(seed)) return true
  if (!/^[0-9]+$/.test(seed)) return false
  try {
    return BigInt(seed) <= 0xffff_ffff_ffff_ffffn
  } catch {
    return false
  }
}

function maskRuntimeSettingsValue(value: unknown, key = ""): unknown {
  if (typeof value === "string") {
    const upper = key.toUpperCase()
    return upper.includes("KEY") ||
      upper.includes("TOKEN") ||
      upper.includes("SECRET")
      ? maskSecret(value)
      : value
  }
  if (Array.isArray(value)) {
    return value.map((item) => maskRuntimeSettingsValue(item, key))
  }
  if (value && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([childKey, childValue]) => [
        childKey,
        maskRuntimeSettingsValue(childValue, childKey)
      ])
    )
  }
  return value
}

export function ThirdPartyApi() {
  const [store, setStore] = useState<ThirdPartyApiStore>({
    activeProviderId: OFFICIAL_PROVIDER_ID,
    providers: []
  })
  const [editor, setEditor] = useState<ProviderEditorState | null>(null)
  const [filePath, setFilePath] = useState("")
  const [dirty, setDirty] = useState(false)
  const [saving, setSaving] = useState(false)
  const [loading, setLoading] = useState(false)
  const [modelsLoading, setModelsLoading] = useState(false)
  const [showKey, setShowKey] = useState(false)
  const editorConfig = editor?.provider ?? null
  const activeOfficial = store.activeProviderId === OFFICIAL_PROVIDER_ID
  const hasLegacyKey = useMemo(
    () => store.providers.some((p) => p.legacyApiKey),
    [store]
  )
  const editorRef = useRef(editor)
  const jsonField = useRef<HTMLTextAreaElement>(null)

  const load = useCallback(async () => {
    setLoading(true)
    try {
      const nextStore = await loadThirdPartyApiStoreAsync()
      setStore(nextStore)
      const path = await claudeSettingsPath("global")
      setFilePath(path)
    } catch (e) {
      toast.error(`读取配置失败: ${String(e)}`)
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    load()
  }, [load])

  useEffect(() => {
    editorRef.current = editor
  }, [editor])

  useEffect(() => {
    return subscribeSettingsBus("thirdPartyApi", () => {
      if (!editorRef.current) void load()
    })
  }, [load])

  const update = (patch: Partial<ThirdPartyApiProvider>) => {
    setEditor((cur) =>
      cur ? { ...cur, provider: { ...cur.provider, ...patch } } : cur
    )
    setDirty(true)
  }

  const updateModels = (patch: Partial<ModelMapping>) => {
    setEditor((cur) =>
      cur
        ? {
            ...cur,
            provider: {
              ...cur.provider,
              models: { ...cur.provider.models, ...patch }
            }
          }
        : cur
    )
    setDirty(true)
  }

  const updateModelSupports1m = (patch: Partial<ModelSupports1mMapping>) => {
    setEditor((cur) =>
      cur
        ? {
            ...cur,
            provider: {
              ...cur.provider,
              modelSupports1m: {
                ...cur.provider.modelSupports1m,
                ...patch
              }
            }
          }
        : cur
    )
    setDirty(true)
  }

  const editProvider = (id: string) => {
    if (id === OFFICIAL_PROVIDER_ID) return
    const provider = store.providers.find((p) => p.id === id)
    if (!provider) return
    setShowKey(false)
    setEditor({
      mode: "edit",
      originalId: id,
      provider: createThirdPartyApiProvider(provider)
    })
    setDirty(false)
  }

  const addProvider = () => {
    const provider = createThirdPartyApiProvider({
      enabled: true
    })
    setShowKey(false)
    setEditor({
      mode: "new",
      originalId: null,
      provider
    })
    setDirty(false)
  }

  const removeProvider = async (provider: ThirdPartyApiProvider) => {
    const { id, providerName } = provider
    const active = id === store.activeProviderId
    if (!await confirm(`删除「${providerName}」及其密钥？${active ? "下次发送将恢复使用 Claude 官方。" : ""}`,
      { title: "删除供应商", kind: "warning", okLabel: "删除", cancelLabel: "取消" })) return
    setSaving(true)
    try {
      const current = loadThirdPartyApiStore()
      saveThirdPartyApiStore({
        activeProviderId: current.activeProviderId === id ? OFFICIAL_PROVIDER_ID : current.activeProviderId,
        providers: current.providers.filter((p) => p.id !== id)
      })
      await deleteProviderApiKey(id).catch((error) => toast.warning(`供应商已移除，但系统密钥未删除：${String(error)}`))
    } catch (error) {
      toast.error(`删除失败：${String(error)}`)
    } finally {
      setSaving(false)
    }
  }

  const closeEditor = async () => {
    if (saving) return
    if (dirty && !await confirm("放弃未保存的供应商设置？", { okLabel: "放弃", cancelLabel: "继续编辑" })) return
    setEditor(null)
    setShowKey(false)
    setDirty(false)
  }

  const announceSaveResult = (
    stored: "keychain" | "localstorage" | "empty"
  ) => {
    if (stored === "localstorage") {
      toast.warning("API Key 暂存为明文", {
        description:
          "系统钥匙串恢复后，重新保存该供应商即可加密。"
      })
    } else {
      toast.success("第三方 API 配置已保存")
    }
  }

  const saveLocal = async () => {
    if (!editor) return
    const provider = createThirdPartyApiProvider(editor.provider)
    if (!provider.providerName.trim()) {
      toast.error("请填写供应商名称")
      return
    }
    if (!validate(provider)) return
    setSaving(true)
    try {
      const current = loadThirdPartyApiStore()
      if (editor.mode === "new") current.providers.push(provider)
      else {
        const index = current.providers.findIndex((p) => p.id === editor.originalId)
        if (index < 0) throw new Error("供应商已被删除，请重新打开列表")
        current.providers[index] = provider
      }
      // A key read when the editor opened must never be downgraded by a later metadata edit.
      const original = store.providers.find((p) => p.id === provider.id)
      const writeKey = !original || original.legacyApiKey || original.apiKey !== provider.apiKey
      const result = writeKey ? await saveThirdPartyApiStoreAsync(current, provider.id) : saveThirdPartyApiStore(current)
      const refreshed = await loadThirdPartyApiStoreAsync()
      setStore(refreshed)
      setEditor({ mode: "edit", originalId: provider.id, provider: refreshed.providers.find((p) => p.id === provider.id) ?? provider })
      setDirty(false)
      setShowKey(false)
      announceSaveResult(result?.stored ?? "empty")
    } catch (e) {
      toast.error(`保存失败：${String(e)}`)
    } finally {
      setSaving(false)
    }
  }

  const validate = (target: ThirdPartyApiProvider): boolean => {
    if (!trimApiUrl(target.requestUrl)) {
      toast.error("请填写请求地址")
      return false
    }
    if (!target.apiKey.trim()) {
      toast.error("请填写 API Key")
      return false
    }
    try {
      buildClaudeRuntimeSettingsPreview(target)
    } catch (error) {
      const details = jsonField.current?.closest("details")
      if (details) details.open = true
      jsonField.current?.focus()
      toast.error(String(error))
      return false
    }
    if (
      !target.cacheHitOptimizationEnabled &&
      target.cchRewriteEnabled &&
      target.inputFormat !== "anthropic"
    ) {
      toast.error("CCH 重算仅支持 Anthropic Messages 输入格式")
      return false
    }
    if (
      !target.cacheHitOptimizationEnabled &&
      target.cchRewriteEnabled &&
      !isValidCchSeed(target.cchSeed)
    ) {
      toast.error("请填写有效的 CCH seed，可使用 0x 开头的 64 位十六进制值")
      return false
    }
    return true
  }

  const activateProvider = (providerId: string) => {
    try {
      const current = loadThirdPartyApiStore()
      if (providerId !== OFFICIAL_PROVIDER_ID) {
        const target = store.providers.find((p) => p.id === providerId)
        if (!target || !current.providers.some((p) => p.id === providerId)) throw new Error("找不到供应商")
        if (!validate(target)) return
      }
      saveThirdPartyApiStore({ ...current, activeProviderId: providerId })
    } catch (e) {
      toast.error(`切换失败：${String(e)}`)
    }
  }

  const loadModels = async () => {
    if (!editorConfig) return
    if (!validate(editorConfig)) return
    setModelsLoading(true)
    try {
      const proxy = buildProxyEnv(await loadProxyAsync())
      const list = await fetchProviderModels({
        requestUrl: editorConfig.requestUrl,
        apiKey: editorConfig.apiKey,
        authField: editorConfig.authField,
        inputFormat: editorConfig.inputFormat,
        useFullUrl: editorConfig.useFullUrl,
        proxyUrl: proxy.HTTPS_PROXY,
        noProxy: proxy.NO_PROXY
      })
      if (editorRef.current !== editor) return
      update({ availableModels: list })
      toast.success(`已获取 ${list.length} 个模型，保存后生效`)
    } catch (e) {
      toast.error(`获取模型列表失败: ${String(e)}`)
    } finally {
      setModelsLoading(false)
    }
  }

  const preview = useMemo(() => {
    if (!editorConfig) return ""
    try {
      return JSON.stringify(
        maskRuntimeSettingsValue(buildClaudeRuntimeSettingsPreview(editorConfig)),
        null,
        2
      )
    } catch (error) {
      return `配置错误：${String(error)}`
    }
  }, [editorConfig])

  const requestPlaceholder = editorConfig
    ? requestUrlPlaceholder(editorConfig.inputFormat, editorConfig.useFullUrl)
    : ANTHROPIC_API_BASE_URL
  const editorModelOptions = editorConfig
    ? providerModelInputOptions(editorConfig)
    : []
  const cachedModelCount = editorConfig?.availableModels.length ?? 0
  const editorProxyRequirement = editorConfig
    ? localProxyRequirementText(editorConfig)
    : null
  const editorRequiresLocalProxy = editorConfig
    ? thirdPartyApiRequiresLocalProxy(editorConfig)
    : false
  const editorUsesLocalProxy = editorConfig
    ? thirdPartyApiUsesLocalProxy(editorConfig)
    : false
  const renderModelSupports1mCell = (row: ModelRoleRow) => {
    const key = row.supports1mKey
    if (!key) {
      return <div className="text-xs text-muted-foreground">不适用</div>
    }
    return (
      <div className="flex items-center gap-2">
        <Checkbox
          checked={editorConfig?.modelSupports1m[key] ?? false}
          onCheckedChange={(checked) =>
            updateModelSupports1m({
              [key]: checked === true
            } as Partial<ModelSupports1mMapping>)
          }
          disabled={loading || saving}
          aria-label={`${row.label} 声明支持 1M`}
        />
        <span className="text-xs text-muted-foreground">1M</span>
      </div>
    )
  }

  if (editor && editorConfig) {
    return (
      <div className="flex-1 min-h-0 flex flex-col">
        <div className="px-8 pt-8 pb-4 shrink-0">
          <div className="flex items-center justify-between gap-3">
            <h2 className="flex items-center gap-2 text-xl font-semibold">
              <Button size="icon" variant="ghost" onClick={closeEditor} aria-label="返回供应商列表" disabled={saving}>
                <ArrowLeft />
              </Button>
              {editor.mode === "new" ? "新增供应商" : "编辑供应商"}
            </h2>
            {editor.originalId === store.activeProviderId && <CurrentBadge />}
          </div>
        </div>

        <ScrollArea className="flex-1 min-h-0">
          <div className="space-y-6 px-8 pb-6 pt-2">
            <SettingsCard>
              <div className="grid grid-cols-1 gap-5 md:grid-cols-2">
                <StackField label="供应商名称" htmlFor="provider-providerName">
                  <Input
                    id="provider-providerName"
                  value={editorConfig.providerName}
                    onChange={(e) =>
                      update({ providerName: e.target.value })
                    }
                    placeholder="Anthropic"
                    disabled={loading || saving}
                  />
                </StackField>
                <StackField label="备注" htmlFor="provider-remark">
                  <Input
                    id="provider-remark"
                  value={editorConfig.remark}
                    onChange={(e) => update({ remark: e.target.value })}
                    placeholder="Claude API"
                    disabled={loading || saving}
                  />
                </StackField>
              </div>

              <StackField label="官网链接" htmlFor="provider-officialUrl">
                <Input
                  id="provider-officialUrl"
                value={editorConfig.officialUrl}
                  onChange={(e) => update({ officialUrl: e.target.value })}
                  placeholder={ANTHROPIC_DOC_URL}
                  className="font-mono text-xs"
                  disabled={loading || saving}
                />
              </StackField>

              <StackField label="API Key" htmlFor="provider-apiKey">
                <div className="relative">
                  <Input
                    type={showKey ? "text" : "password"}
                    id="provider-apiKey"
                  value={editorConfig.apiKey}
                    onChange={(e) => update({ apiKey: e.target.value })}
                    className="no-native-password-reveal font-mono text-xs pr-10"
                    autoComplete="off"
                    disabled={loading || saving}
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    className="absolute right-0 top-0 size-9 text-muted-foreground"
                    onClick={() => setShowKey((v) => !v)}
                    disabled={!editorConfig.apiKey}
                    aria-label={showKey ? "隐藏 API Key" : "显示 API Key"}
                  >
                    {showKey ? <EyeOff /> : <Eye />}
                  </Button>
                </div>
              </StackField>

              <div className="space-y-2">
                <div className="flex items-center justify-between gap-3">
                  <Label className="text-sm font-medium" htmlFor="provider-url">请求地址</Label>
                  <Label htmlFor="provider-full-url" className="flex items-center gap-2 text-xs text-muted-foreground">
                    完整端点 URL
                    <Checkbox id="provider-full-url"
                      checked={editorConfig.useFullUrl}
                      onCheckedChange={(useFullUrl) =>
                        update({ useFullUrl: useFullUrl === true })
                      }
                      disabled={loading || saving}
                    />
                  </Label>
                </div>
                <Input
                  id="provider-url"
                  value={editorConfig.requestUrl}
                  onChange={(e) => update({ requestUrl: e.target.value })}
                  placeholder={requestPlaceholder}
                  className="font-mono text-xs"
                  disabled={loading || saving}
                />
              </div>
            </SettingsCard>

            <SettingsCard>
              <SettingsCardTitle>协议映射</SettingsCardTitle>
              <Row label="输入格式">
                <Select
                  aria-label="输入格式"
                  value={editorConfig.inputFormat}
                  onChange={(e) =>
                    update({
                      inputFormat: e.target.value as ProviderInputFormat
                    })
                  }
                  options={INPUT_FORMAT_OPTIONS}
                  disabled={loading || saving}
                  triggerClassName="max-w-[360px]"
                />
              </Row>
              {editorConfig.inputFormat === "anthropic" && (
                <Row label="认证字段">
                  <Select
                    aria-label="认证字段"
                    value={editorConfig.authField}
                    onChange={(e) =>
                      update({
                        authField: e.target.value as ProviderAuthField
                      })
                    }
                    options={AUTH_FIELD_OPTIONS}
                    disabled={loading || saving}
                    triggerClassName="max-w-[360px]"
                  />
                </Row>
              )}
              <div className="space-y-2 rounded-md border bg-muted/40 px-3 py-3">
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0 space-y-1">
                    <Label
                      htmlFor="third-party-local-proxy"
                      className="text-sm font-medium"
                    >
                      通过 Claudinal 本地转发
                    </Label>
                  </div>
                  <Checkbox
                    id="third-party-local-proxy"
                    checked={editorUsesLocalProxy}
                    disabled={loading || saving || editorRequiresLocalProxy}
                    onCheckedChange={(checked) =>
                      update({ routingMode: checked ? "proxy" : "direct" })
                    }
                  />
                </div>
                {editorProxyRequirement ? (
                  <SettingsHint>{editorProxyRequirement}</SettingsHint>
                ) : null}
              </div>
            </SettingsCard>

            <SettingsCard>
              <div className="flex items-start justify-between gap-3">
                <div>
                  <SettingsCardTitle>模型映射</SettingsCardTitle>
                </div>
                <Button
                  variant="outline"
                  size="sm"
                  onClick={loadModels}
                  disabled={loading || saving || modelsLoading}
                >
                  <Download className={modelsLoading ? "animate-pulse" : ""} />
                  {modelsLoading ? "获取中…" : "获取模型列表"}
                </Button>
              </div>

              {cachedModelCount > 0 && <SettingsHint>{cachedModelCount} 个可选模型</SettingsHint>}

              {/* 不能 overflow-hidden：ModelInput 的建议下拉是 absolute 定位，会被裁掉；表头单独补顶部圆角 */}
              <div className="rounded-lg border">
                <div className="grid grid-cols-[8rem_minmax(0,1fr)_7rem] gap-3 rounded-t-lg border-b bg-muted/40 px-3 py-2 text-xs font-medium text-muted-foreground">
                  <div>模型角色</div>
                  <div>实际请求模型</div>
                  <div>声明支持 1M</div>
                </div>
                {MODEL_ROLE_ROWS.map((row) => (
                  <div
                    key={row.role}
                    className="grid grid-cols-[8rem_minmax(0,1fr)_7rem] items-center gap-3 border-b px-3 py-2 last:border-b-0"
                  >
                    <Label htmlFor={row.modelKey} className="text-sm font-medium">{row.label}</Label>
                    <ModelInput
                      id={row.modelKey}
                      disabled={saving}
                      value={editorConfig.models[row.modelKey]}
                      onChange={(value) =>
                        updateModels({
                          [row.modelKey]: value
                        } as Partial<ModelMapping>)
                      }
                      options={editorModelOptions}
                    />
                    {renderModelSupports1mCell(row)}
                  </div>
                ))}
              </div>

              <div className="grid grid-cols-1 gap-5 md:grid-cols-2">
                <StackField label="默认模型" htmlFor="provider-model">
                  <ModelInput id="provider-model" disabled={saving} value={editorConfig.models.mainModel}
                    onChange={(mainModel) => updateModels({ mainModel })} options={editorModelOptions} />
                </StackField>
                <StackField label="子智能体模型" htmlFor="provider-agent">
                  <ModelInput id="provider-agent" disabled={saving} value={editorConfig.models.subagentModel}
                    onChange={(subagentModel) => updateModels({ subagentModel })} options={editorModelOptions} />
                </StackField>
              </div>
            </SettingsCard>

            <SettingsCard>
              <div>
                <SettingsCardTitle>会话选项</SettingsCardTitle>
              </div>
              <div className="space-y-3 rounded-md border bg-muted/40 px-3 py-3">
                <RuntimeOption
                  id="third-party-cache-hit-optimization"
                  checked={editorConfig.cacheHitOptimizationEnabled}
                  disabled={loading || saving}
                  label="优化提示缓存"
                  description="关闭非必要流量和请求归属标识。"
                  onCheckedChange={(cacheHitOptimizationEnabled) =>
                    update({ cacheHitOptimizationEnabled })
                  }
                />
                <RuntimeOption
                  id="third-party-enable-prompt-caching-1h"
                  checked={editorConfig.enablePromptCaching1h}
                  disabled={loading || saving}
                  label="请求 1 小时缓存"
                  description="可能增加缓存写入费用。"
                  onCheckedChange={(enablePromptCaching1h) =>
                    update({ enablePromptCaching1h })
                  }
                />
                {!editorConfig.cacheHitOptimizationEnabled && (
                  <div className="space-y-3 rounded-md border bg-background px-3 py-3">
                    <RuntimeOption
                      id="third-party-cch-rewrite"
                      checked={editorConfig.cchRewriteEnabled}
                      disabled={loading || saving}
                      label="按 seed 重算 CCH"
                      description="高级兼容选项。保留归属提示块时，Claudinal 会在转发 Anthropic Messages 请求前用 seed 重算 cch。"
                      onCheckedChange={(cchRewriteEnabled) =>
                        update({ cchRewriteEnabled })
                      }
                    />
                    <div className="space-y-2 pl-7">
                      <Label
                        htmlFor="third-party-cch-seed"
                        className="text-xs text-muted-foreground"
                      >
                        CCH seed
                      </Label>
                      <Input
                        id="third-party-cch-seed"
                        value={editorConfig.cchSeed}
                        onChange={(e) => update({ cchSeed: e.target.value })}
                        placeholder="0x6E52736AC806831E"
                        className="font-mono text-xs"
                        disabled={
                          loading || saving || !editorConfig.cchRewriteEnabled
                        }
                      />
                    </div>
                  </div>
                )}
                <div className="space-y-3 rounded-md border bg-background px-3 py-3">
                  <RuntimeOption
                    id="third-party-disable-telemetry"
                    checked={editorConfig.disableTelemetry}
                    disabled={loading || saving}
                    label="禁用遥测"
                    description={editorConfig.cacheHitOptimizationEnabled ? "缓存优化已包含此项。" : undefined}
                    onCheckedChange={(disableTelemetry) =>
                      update({ disableTelemetry })
                    }
                  />
                  <RuntimeOption
                    id="third-party-hide-ai-attribution"
                    checked={editorConfig.hideAiAttribution}
                    disabled={loading || saving}
                    label="隐藏 AI 署名"
                    onCheckedChange={(hideAiAttribution) =>
                      update({ hideAiAttribution })
                    }
                  />
                  <RuntimeOption
                    id="third-party-agent-teams"
                    checked={editorConfig.agentTeamsEnabled}
                    disabled={loading || saving}
                    label="智能体团队（Teammates）"
                    onCheckedChange={(agentTeamsEnabled) =>
                      update({ agentTeamsEnabled })
                    }
                  />
                  <RuntimeOption
                    id="third-party-tool-search"
                    checked={editorConfig.toolSearchEnabled}
                    disabled={loading || saving}
                    label="启用 Tool Search"
                    description="需要网关支持 tool_reference。"
                    onCheckedChange={(toolSearchEnabled) =>
                      update({ toolSearchEnabled })
                    }
                  />
                  <RuntimeOption
                    id="third-party-context-1m-beta"
                    checked={editorConfig.context1mBetaEnabled}
                    disabled={loading || saving}
                    label="注入 1M 上下文标志"
                    description="仅适用于已声明支持 1M 的模型，将启用本地转发。"
                    onCheckedChange={(context1mBetaEnabled) =>
                      update({ context1mBetaEnabled })
                    }
                  />
                  <RuntimeOption
                    id="third-party-max-thinking"
                    checked={editorConfig.maxThinkingEnabled}
                    disabled={loading || saving}
                    label="最大强度思考"
                    description="仅对支持该档位的模型生效。"
                    onCheckedChange={(maxThinkingEnabled) =>
                      update({ maxThinkingEnabled })
                    }
                  />
                </div>
              </div>
              <details className="space-y-3 border-t pt-3">
                <summary className="cursor-pointer text-sm font-medium">自定义 JSON</summary>
                <Textarea
                  ref={jsonField}
                  aria-label="自定义 JSON"
                  value={editorConfig.runtimeSettingsJson}
                  onChange={(e) => update({ runtimeSettingsJson: e.target.value })}
                  placeholder={`{\n  "model": "opus[1m]",\n  "alwaysThinkingEnabled": true\n}`}
                  className="min-h-32 font-mono text-xs"
                  disabled={loading || saving}
                />
                <SettingsHint>
                  env 可添加自定义变量。ANTHROPIC_*、CLAUDINAL_PROXY_* 和 API Key 由上方字段管理。
                </SettingsHint>
              </details>
            </SettingsCard>

            <details className="space-y-3 rounded-lg border bg-muted/40 p-4">
              <summary className="cursor-pointer text-sm font-medium">配置预览</summary>
              <pre className="max-h-64 overflow-auto rounded-md bg-background border p-3 text-xs font-mono leading-relaxed">
                {preview}
              </pre>
            </details>
          </div>
        </ScrollArea>

        <div className="px-8 py-4 shrink-0 flex items-center gap-2 border-t">
          <Button
            type="button"
            onClick={saveLocal}
            disabled={!dirty || loading || saving}
          >
            <Save />
            {saving ? "保存中…" : "保存供应商"}
          </Button>
          {dirty && <span className="text-xs text-warn">有未保存的修改</span>}
        </div>
      </div>
    )
  }

  return (
    <div className="flex-1 min-h-0 flex flex-col">
      <div className="px-8 pt-8 pb-4 shrink-0 flex items-start justify-between gap-3">
        <div>
          <h2 className="text-xl font-semibold flex items-center gap-2">
            <Key className="size-5" />
            第三方 API
          </h2>
          <p className="text-sm text-muted-foreground mt-1">
            切换后从下次发送生效。
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button
            variant="outline"
            size="sm"
            onClick={load}
            disabled={loading || saving}
          >
            <RefreshCw className={loading ? "animate-spin" : ""} />
            刷新
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={() =>
              filePath && openPath(filePath).catch((e) => toast.error(String(e)))
            }
            disabled={!filePath}
          >
            <ExternalLink className="size-3.5" />
            打开 settings.json
          </Button>
        </div>
      </div>

      <ScrollArea className="flex-1 min-h-0">
        <div className="px-8 pb-6 pt-2 w-full space-y-6">
          <SettingsCard className="space-y-3">
            {hasLegacyKey && (
              <SettingsCallout tone="warn">
                部分密钥仍为明文。系统钥匙串可用后，重新保存对应供应商即可迁移。
              </SettingsCallout>
            )}
            <div className="flex justify-end gap-2">
              <Button variant="outline" size="sm" onClick={addProvider} disabled={loading || saving}>
                <Plus />
                新增供应商
              </Button>
            </div>
            <div className="space-y-3">
              <ProviderCard
                title="Claude CLI 官方登录"
                subtitle="使用 Claude Code 自身的登录与配置"
                active={activeOfficial}
                onApply={() => activateProvider(OFFICIAL_PROVIDER_ID)}
                applyLabel="使用官方"
                busy={loading || saving}
                initials="CLI"
              />
              {store.providers.length === 0 ? (
                <SettingsEmptyState>
                  <Key className="mb-3 size-6 text-muted-foreground" />
                  <div className="text-sm font-medium">还没有第三方供应商</div>
                </SettingsEmptyState>
              ) : (
                store.providers.map((provider) => (
                  <ProviderCard
                    key={provider.id}
                    title={provider.providerName || "未命名供应商"}
                    subtitle={
                      provider.remark ||
                      provider.officialUrl ||
                      provider.requestUrl ||
                      "第三方 API"
                    }
                    active={store.activeProviderId === provider.id}
                    onApply={() => activateProvider(provider.id)}
                    applyLabel="启用"
                    busy={loading || saving}
                    onEdit={() => editProvider(provider.id)}
                    onRemove={() => removeProvider(provider)}
                  />
                ))
              )}
            </div>
          </SettingsCard>

        </div>
      </ScrollArea>

    </div>
  )
}

function StackField({
  label,
  htmlFor,
  children
}: {
  label: string
  htmlFor: string
  children: React.ReactNode
}) {
  return (
    <div className="space-y-2">
      <Label htmlFor={htmlFor} className="text-sm font-medium">{label}</Label>
      {children}
    </div>
  )
}

function Row({
  label,
  children
}: {
  label: string
  children: React.ReactNode
}) {
  return (
    <div className="flex items-center gap-3">
      <Label className="w-24 text-xs shrink-0">{label}</Label>
      {children}
    </div>
  )
}

function RuntimeOption({
  id,
  checked,
  disabled,
  label,
  description,
  onCheckedChange
}: {
  id: string
  checked: boolean
  disabled?: boolean
  label: string
  description?: string
  onCheckedChange: (checked: boolean) => void
}) {
  return (
    <div className="flex items-start gap-3">
      <Checkbox
        id={id}
        checked={checked}
        disabled={disabled}
        onCheckedChange={(value) => onCheckedChange(value === true)}
        className="mt-0.5"
      />
      <div className="min-w-0 space-y-1">
        <Label htmlFor={id} className="text-sm">
          {label}
        </Label>
        {description && <div className="text-xs leading-relaxed text-muted-foreground">{description}</div>}
      </div>
    </div>
  )
}

function ProviderCard({
  title,
  subtitle,
  initials,
  active,
  onApply,
  applyLabel,
  busy,
  onEdit,
  onRemove
}: {
  title: string
  subtitle: string
  initials?: string
  active: boolean
  onApply: () => void
  applyLabel: string
  busy?: boolean
  onEdit?: () => void
  onRemove?: () => void
}) {
  const displayInitials = initials ?? title
    .split(/\s+/)
    .map((part) => part[0])
    .join("")
    .slice(0, 2)
    .toUpperCase()
  return (
    <div
      className={cn(
        "flex min-h-[66px] items-center gap-3 rounded-lg border p-3",
        active ? "border-primary/45 bg-primary/5" : "bg-card"
      )}
    >
      <div className="flex min-w-0 flex-1 items-center gap-3">
        <div
          className={cn(
            "grid size-10 shrink-0 place-items-center rounded-md border text-xs font-semibold",
            active
              ? "border-primary/20 bg-primary/10 text-primary"
              : "bg-muted text-muted-foreground"
          )}
        >
          {displayInitials || "API"}
        </div>
        <div className="min-w-0">
          <div className="text-sm font-semibold truncate">{title}</div>
          <div className="text-xs text-muted-foreground truncate">
            {subtitle}
          </div>
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {active ? <CurrentBadge /> : <Button type="button" size="sm" onClick={onApply} disabled={busy}>
          <Play className="size-3.5" />
          {applyLabel}
        </Button>}
        {onEdit && (
          <Button type="button" variant="outline" size="sm" onClick={onEdit} disabled={busy}>
            <Pencil className="size-3.5" />
            编辑
          </Button>
        )}
        {onRemove && (
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-8 text-muted-foreground hover:text-destructive"
            disabled={busy}
            onClick={onRemove}
            aria-label={`删除供应商 ${title}`}
          >
            <Trash2 className="size-4" />
          </Button>
        )}
      </div>
    </div>
  )
}

function CurrentBadge() {
  return (
    <Badge
      variant="outline"
      className="border-primary/30 bg-primary/10 font-sans text-primary"
    >
      当前使用
    </Badge>
  )
}

function ModelInput({
  id, disabled, value, onChange, options
}: {
  id: string
  disabled: boolean
  value: string
  onChange: (value: string) => void
  options: string[]
}) {
  const [open, setOpen] = useState(false)
  const [index, setIndex] = useState(-1)
  const matches = useMemo(() => filterModelOptions(options, value), [options, value])
  const visible = open && options.length > 0
  const select = (model: string) => {
    onChange(model)
    setOpen(false)
  }

  return (
    <div className="relative">
      <Input
        id={id}
        disabled={disabled}
        value={value}
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={visible}
        aria-controls={visible ? `${id}-options` : undefined}
        aria-activedescendant={visible && index >= 0 ? `${id}-${index}` : undefined}
        onFocus={() => { setIndex(-1); setOpen(true) }}
        onBlur={() => setOpen(false)}
        onChange={(e) => { onChange(e.target.value); setIndex(-1); setOpen(true) }}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing) return
          if ((e.key === "ArrowDown" || e.key === "ArrowUp") && matches.length) {
            e.preventDefault()
            setOpen(true)
            setIndex((current) => e.key === "ArrowDown" ? (current + 1) % matches.length
              : current <= 0 ? matches.length - 1 : current - 1)
          } else if (visible && e.key === "Enter" && matches[index]) {
            e.preventDefault()
            select(matches[index])
          } else if (visible && e.key === "Escape") {
            e.preventDefault()
            e.stopPropagation()
            setOpen(false)
          }
        }}
        placeholder="选择或输入模型 ID"
        className="font-mono text-xs"
      />
      {visible && (
        <div id={`${id}-options`} role="listbox"
          className="absolute z-30 mt-1 max-h-56 w-full overflow-auto rounded-md border bg-popover p-1 shadow-lg">
          {!matches.length && <div className="px-2 py-2 text-xs text-muted-foreground">没有匹配的模型</div>}
          {matches.map((model, i) => (
            <button key={model} type="button" role="option" tabIndex={-1}
              id={`${id}-${i}`} aria-selected={model === value}
              ref={i === index ? (node) => node?.scrollIntoView({ block: "nearest" }) : undefined}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => select(model)}
              className={cn("block w-full truncate rounded-sm px-2 py-1.5 text-left font-mono text-xs hover:bg-accent",
                i === index && "bg-accent", model === value && "font-medium text-primary")}>
              {model}
            </button>
          ))}
        </div>
      )}
    </div>
  )
}

function compactModelText(value: string): string {
  return value.toLowerCase().replace(/[^a-z0-9]+/g, "")
}

function fuzzyIncludes(model: string, query: string): boolean {
  const compactModel = compactModelText(model)
  const compactQuery = compactModelText(query)
  if (!compactQuery) return true
  if (compactModel.includes(compactQuery)) return true
  let index = 0
  for (const char of compactModel) {
    if (char === compactQuery[index]) index += 1
    if (index === compactQuery.length) return true
  }
  return false
}

function modelMatchScore(model: string, query: string): number {
  const normalizedModel = model.toLowerCase()
  const normalizedQuery = query.trim().toLowerCase()
  if (!normalizedQuery) return 0
  if (normalizedModel === normalizedQuery) return 0
  if (normalizedModel.startsWith(normalizedQuery)) return 1
  if (normalizedModel.includes(normalizedQuery)) return 2
  if (compactModelText(model).includes(compactModelText(query))) return 3
  return 4
}

function filterModelOptions(options: string[], query: string): string[] {
  const trimmed = query.trim()
  if (!trimmed) return options
  return options
    .map((model, index) => ({
      model,
      index,
      score: modelMatchScore(model, trimmed)
    }))
    .filter((item) => fuzzyIncludes(item.model, trimmed))
    .sort((a, b) => a.score - b.score || a.index - b.index)
    .map((item) => item.model)
}

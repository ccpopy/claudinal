import { useCallback, useEffect, useState, useSyncExternalStore } from "react"
import { Download, ExternalLink, Save, Settings2 } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Select } from "@/components/ui/select"
import { PERSISTED_EFFORTS, effortLabel } from "@/lib/composerPrefs"
import { claudeSettingsPath, openPath, patchClaudeSettings, readClaudeSettings } from "@/lib/ipc"
import { installedCliCapabilities } from "@/lib/installedCliCapabilities"
import { emitSettingsBus } from "@/lib/settingsBus"
import { ConfigExportPage } from "./ConfigExportDialog"
import {
  SettingsCard, SettingsSection, SettingsSectionBody, SettingsSectionFooter, SettingsSectionHeader
} from "./layout"

const EFFORT_OPTIONS = [
  { value: "", label: "跟随 CLI" },
  ...Array.from(PERSISTED_EFFORTS, (value) => ({ value, label: effortLabel(value) }))
]

const CACHE_OPTIONS = [
  { value: "", label: "自动" },
  { value: "5m", label: "5 分钟" },
  { value: "1h", label: "1 小时" }
]

type ConfigKey = "promptCacheTtl" | "subagentPromptCacheTtl" | "model" | "effortLevel" | "language" | "alwaysThinkingEnabled"
type ConfigPatch = Partial<Record<ConfigKey, boolean | string | null>>

export function Config() {
  const { capabilities } = useSyncExternalStore(installedCliCapabilities.subscribe, installedCliCapabilities.getSnapshot)
  const [settings, setSettings] = useState<Record<string, unknown> | null>(null)
  const [patch, setPatch] = useState<ConfigPatch>({})
  const [filePath, setFilePath] = useState("")
  const [error, setError] = useState("")
  const [saving, setSaving] = useState(false)
  const [showExport, setShowExport] = useState(false)
  const dirty = Object.keys(patch).length > 0

  const load = useCallback(async () => {
    setError("")
    try {
      setFilePath(await claudeSettingsPath("global"))
      setSettings(await readClaudeSettings("global") ?? {})
    } catch (e) {
      setError(String(e))
    }
  }, [])

  useEffect(() => { void load() }, [load])

  const update = (key: ConfigKey, value: string | boolean | null) => {
    setPatch((current) => {
      const next = { ...current }
      if ((settings?.[key] ?? null) === value) delete next[key]
      else next[key] = value
      return next
    })
  }

  const save = async () => {
    setSaving(true)
    try {
      const changes = { ...patch }
      for (const key of ["model", "language"] as const) {
        if (typeof changes[key] === "string") changes[key] = changes[key].trim() || null
      }
      setSettings(await patchClaudeSettings("global", changes))
      setPatch({})
      emitSettingsBus("composerPrefs")
      toast.success("已保存全局配置")
    } catch (e) {
      toast.error(`保存失败：${String(e)}`)
    } finally {
      setSaving(false)
    }
  }

  const form: Record<string, unknown> = { ...settings, ...patch }
  if (showExport && settings) {
    for (const [key, value] of Object.entries(patch)) if (value === null) delete form[key]
    return <ConfigExportPage settings={form} onBack={() => setShowExport(false)} />
  }
  const text = (key: ConfigKey) => typeof form[key] === "string" ? form[key] : ""
  const effort = text("effortLevel")
  const invalidEffort = !!effort && !PERSISTED_EFFORTS.has(effort)
  return (
    <SettingsSection>
      <SettingsSectionHeader icon={Settings2} title="全局配置"
        actions={<Button variant="outline" size="sm" disabled={!filePath} title={filePath}
          onClick={() => openPath(filePath).catch((e) => toast.error(String(e)))}>
          <ExternalLink className="size-3.5" />打开 settings.json
        </Button>}
      />
      <SettingsSectionBody>
        {error ? <SettingsCard>
          <div role="alert" className="break-words text-sm text-destructive">读取失败：{error}</div>
          <Button onClick={load} variant="outline" size="sm">重新读取</Button>
        </SettingsCard> : !settings ? <div role="status">读取中…</div> :
          <SettingsCard>
            <fieldset disabled={saving} className="grid grid-cols-[auto_minmax(0,1fr)] items-center gap-4 text-sm">
              <label htmlFor="cli-model">默认模型</label>
              <Input id="cli-model" value={text("model")} onChange={(e) => update("model", e.target.value || null)}
                placeholder="模型别名或完整名称" className="font-mono text-xs" />
              <label htmlFor="cli-effort">思考强度</label>
              <div className="space-y-1">
                <Select id="cli-effort" value={effort} onChange={(e) => update("effortLevel", e.target.value || null)}
                  options={invalidEffort ? [{ value: effort, label: `${effort}（无效）` }, ...EFFORT_OPTIONS] : EFFORT_OPTIONS}
                  triggerClassName="max-w-[260px]" />
                {invalidEffort && <div role="alert" className="text-xs text-warn">请选择可保存的档位，或选「跟随 CLI」清除。</div>}
              </div>
              <label htmlFor="cli-language">回复语言</label>
              <Input id="cli-language" value={text("language")} onChange={(e) => update("language", e.target.value || null)}
                placeholder="如 Chinese、English" />
              <label htmlFor="cli-thinking">扩展思考</label>
              <Select id="cli-thinking" value={form.alwaysThinkingEnabled === false ? "off" : ""}
                onChange={(e) => update("alwaysThinkingEnabled", e.target.value === "off" ? false : null)}
                options={[{ value: "", label: "自动" }, { value: "off", label: "关闭" }]} triggerClassName="max-w-[260px]" />
            </fieldset>
            {capabilities?.promptCacheTtl === "supported" && <details className="border-t pt-3 text-sm">
              <summary className="cursor-pointer">提示缓存</summary>
              <fieldset disabled={saving} className="mt-3 grid grid-cols-[auto_minmax(0,1fr)] items-center gap-3">
                <label htmlFor="cli-cache">主会话</label>
                <Select id="cli-cache" value={text("promptCacheTtl")} options={CACHE_OPTIONS}
                  onChange={(e) => update("promptCacheTtl", e.target.value || null)} triggerClassName="max-w-[260px]" />
                <label htmlFor="cli-agent-cache">子智能体和后台任务</label>
                <Select id="cli-agent-cache" value={text("subagentPromptCacheTtl")} options={CACHE_OPTIONS}
                  onChange={(e) => update("subagentPromptCacheTtl", e.target.value || null)} triggerClassName="max-w-[260px]" />
              </fieldset>
              <p className="mt-2 text-xs text-muted-foreground">1 小时缓存的写入费用可能更高。</p>
            </details>}
            <Button variant="outline" size="sm" onClick={() => setShowExport(true)} disabled={saving}>
              <Download className="size-3.5" />导出配置
            </Button>
          </SettingsCard>}
      </SettingsSectionBody>
      {settings && <SettingsSectionFooter>
        <Button onClick={save} disabled={!dirty || saving || invalidEffort}>
          <Save />{saving ? "保存中…" : "保存配置"}
        </Button>
      </SettingsSectionFooter>}
    </SettingsSection>
  )
}

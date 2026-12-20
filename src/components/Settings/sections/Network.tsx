import { useEffect, useRef, useState } from "react"
import {
  AlertTriangle,
  CheckCircle2,
  KeyRound,
  Loader2,
  Network as NetworkIcon,
  PlugZap,
  Save,
  ShieldAlert,
  Trash2,
  XCircle
} from "lucide-react"
import { toast } from "sonner"
import { ConfirmDialog } from "@/components/ConfirmDialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Select } from "@/components/ui/select"
import { Separator } from "@/components/ui/separator"
import { Checkbox } from "@/components/ui/checkbox"
import { Textarea } from "@/components/ui/textarea"
import {
  keychainAvailable,
  readClaudeSettings,
  testProxyConnection,
  patchClaudeSettings
} from "@/lib/ipc"
import {
  describeProxy,
  formatProxyUrl,
  loadProxyAsync,
  saveProxy,
  saveProxyAsync,
  DEFAULT_PROXY,
  type ProxyConfig,
  type ProxyProtocol
} from "@/lib/proxy"
import { subscribeSettingsBus } from "@/lib/settingsBus"
import {
  SettingsCard,
  SettingsSection,
  SettingsSectionBody,
  SettingsSectionFooter,
  SettingsSectionHeader
} from "./layout"

const PROTOCOL_OPTIONS: Array<{ value: ProxyProtocol; label: string }> = [
  { value: "http", label: "HTTP" },
  { value: "https", label: "HTTPS" },
  { value: "socks5", label: "SOCKS5" },
  { value: "socks5h", label: "SOCKS5h" }
]

type TestState =
  | { kind: "idle" }
  | { kind: "running"; target: string }
  | {
      kind: "done"
      ok: boolean
      status: number | null
      latency: number
      message: string
      target: string
      ts: number
    }

const TEST_TARGETS = [
  { value: "https://api.anthropic.com", label: "Anthropic API" },
  { value: "https://www.google.com", label: "Google" },
  { value: "https://github.com", label: "GitHub" }
]

type SecretStorage = "keychain" | "localstorage" | "empty" | "unknown"

interface ConflictEntry {
  key: string
  value: string
}

// Claude CLI 启动时会把 settings.json 中 env 字段合并到子进程环境，
// 这些 key 与 Claudinal 注入的代理变量同名，会覆盖 GUI 配置。
const CONFLICT_KEYS = [
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "ALL_PROXY",
  "NO_PROXY",
  "http_proxy",
  "https_proxy",
  "all_proxy",
  "no_proxy"
]

function collectConflicts(env: Record<string, string>): ConflictEntry[] {
  const out: ConflictEntry[] = []
  for (const key of CONFLICT_KEYS) {
    const value = env[key]
    if (typeof value === "string" && value.trim()) {
      out.push({ key, value })
    }
  }
  return out
}

export function Network() {
  // 初始用 DEFAULT_PROXY 占位，避免渲染同步从 localStorage 读漏密码导致的闪烁
  const [config, setConfig] = useState<ProxyConfig>(() => ({ ...DEFAULT_PROXY }))
  const [dirty, setDirty] = useState(false)
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [conflicts, setConflicts] = useState<ConflictEntry[]>([])
  const [conflictsLoading, setConflictsLoading] = useState(false)
  const [confirmCleanup, setConfirmCleanup] = useState(false)
  const [cleanupBusy, setCleanupBusy] = useState(false)
  const [test, setTest] = useState<TestState>({ kind: "idle" })
  const [target, setTarget] = useState<string>(TEST_TARGETS[0].value)
  const [kcOk, setKcOk] = useState<boolean | null>(null)
  const [secretStored, setSecretStored] = useState<SecretStorage>("unknown")
  const dirtyRef = useRef(dirty)
  const [passwordEdited, setPasswordEdited] = useState(false)

  useEffect(() => {
    dirtyRef.current = dirty
  }, [dirty])

  const refreshConflicts = async () => {
    setConflictsLoading(true)
    try {
      const s = await readClaudeSettings("global")
      const env = ((s as { env?: Record<string, string> } | null)?.env) ?? {}
      setConflicts(collectConflicts(env))
    } catch (error) {
      toast.error(`读取代理变量失败：${String(error)}`)
    } finally {
      setConflictsLoading(false)
    }
  }

  useEffect(() => {
    // 检测 settings.json env 是否已设代理 —— CLI 会优先合并 env 覆盖 spawn 注入
    void refreshConflicts()

    // 异步：探测 keychain 可用性 + 加载完整配置（含从 keychain 拿 password）
    let cancelled = false
    keychainAvailable()
      .then((ok) => {
        if (!cancelled) setKcOk(ok)
      })
      .catch(() => {
        if (!cancelled) setKcOk(false)
      })
    loadProxyAsync()
      .then((c) => {
        if (cancelled) return
        setConfig(c)
        setSecretStored(c.password ? "unknown" : "empty")
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    const reload = () => {
      if (dirtyRef.current) return
      loadProxyAsync()
        .then((c) => {
          if (cancelled) return
          setConfig(c)
          setSecretStored(c.password ? "unknown" : "empty")
        })
        .catch((error) => {
          if (!cancelled) {
            toast.error(`读取代理配置失败: ${String(error)}`)
          }
        })
    }
    const off = subscribeSettingsBus("proxy", reload)
    return () => {
      cancelled = true
      off()
    }
  }, [])

  const update = (patch: Partial<ProxyConfig>) => {
    if (patch.password !== undefined) setPasswordEdited(true)
    setTest({ kind: "idle" })
    setConfig((c) => ({ ...c, ...patch }))
    setDirty(true)
  }

  const handleCleanupConflicts = async () => {
    setConfirmCleanup(false)
    setCleanupBusy(true)
    try {
      const raw = (await readClaudeSettings("global")) as
        | (Record<string, unknown> & { env?: Record<string, string> })
        | null
      const keys = conflicts.filter(({ key, value }) => raw?.env?.[key] === value).map(({ key }) => key)
      const removed = keys.length
      if (removed !== conflicts.length) {
        toast.info("代理变量已变化，请核对后再清理")
        await refreshConflicts()
        return
      }
      await patchClaudeSettings("global", { env: Object.fromEntries(keys.map((key) => [key, null])) })
      toast.success(`已从 settings.json 中移除 ${removed} 个代理变量`)
      await refreshConflicts()
    } catch (e) {
      toast.error(`清理失败：${String(e)}`)
    } finally {
      setCleanupBusy(false)
    }
  }

  const save = async () => {
    setSaving(true)
    try {
      if (passwordEdited) {
        const stored = await saveProxyAsync(config)
        setSecretStored(stored)
        setPasswordEdited(false)
        if (stored === "localstorage") {
          toast.warning("密码已保存在本机明文存储中，系统钥匙串不可用")
        }
      } else {
        saveProxy(config)
      }
      setDirty(false)
    } catch (e) {
      toast.error(`保存失败: ${String(e)}`)
    } finally {
      setSaving(false)
    }
  }

  const validEndpoint = !!config.host.trim() && Number(config.port) >= 1 && Number(config.port) <= 65535
  const canTest =
    config.enabled && validEndpoint && !loading && test.kind !== "running"

  const runTest = async () => {
    if (!canTest) return
    const url = formatProxyUrl(config)
    setTest({ kind: "running", target })
    try {
      const r = await testProxyConnection({ url, target })
      setTest({
        kind: "done",
        ok: r.ok,
        status: r.status,
        latency: r.latency_ms,
        message: r.message,
        target,
        ts: Date.now()
      })
    } catch (e) {
      setTest({
        kind: "done",
        ok: false,
        status: null,
        latency: 0,
        message: String(e),
        target,
        ts: Date.now()
      })
    }
  }

  return (
    <SettingsSection>
      <SettingsSectionHeader
        icon={NetworkIcon}
        title="网络代理"
        description="给 Claude CLI、GitHub 检测和应用更新设置网络代理。"
      />

      <SettingsSectionBody>
          {conflicts.length > 0 && (
            <section className="rounded-lg border border-warn/40 bg-warn/10 p-4 flex items-start gap-3">
              <AlertTriangle className="size-4 text-warn shrink-0 mt-0.5" />
              <div className="min-w-0 flex-1 text-xs text-foreground/90 space-y-2">
                <div className="font-medium">
                  settings.json 中的以下变量会覆盖代理设置
                </div>
                <div className="break-all font-mono">{conflicts.map((c) => c.key).join("、")}</div>
                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => setConfirmCleanup(true)}
                    disabled={cleanupBusy}
                  >
                    {cleanupBusy ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : (
                      <Trash2 className="size-3.5" />
                    )}
                    一键清理冲突变量
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={() => void refreshConflicts()}
                    disabled={conflictsLoading || cleanupBusy}
                  >
                    {conflictsLoading ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : null}
                    重新检测
                  </Button>
                </div>
              </div>
            </section>
          )}
          <SettingsCard>
            <fieldset disabled={loading || saving || test.kind === "running"} className="min-w-0 space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <Label htmlFor="proxy-enabled" className="flex items-center gap-2 text-sm">
                  <Checkbox
                    id="proxy-enabled"
                    checked={config.enabled}
                    onCheckedChange={(v) => update({ enabled: v === true })}
                  />
                  启用代理
                </Label>
                {config.enabled && <span className="break-all font-mono text-xs text-muted-foreground">{describeProxy(config)}</span>}
              </div>

              <Separator />

              <Row label="协议">
                <Select
                  aria-label="协议"
                  value={config.protocol}
                  onChange={(e) =>
                    update({ protocol: e.target.value as ProxyProtocol })
                  }
                  disabled={!config.enabled}
                  options={PROTOCOL_OPTIONS}
                  className="font-mono"
                  triggerClassName="max-w-[260px]"
                />
              </Row>

              <Row label="主机">
                <Input
                  aria-label="主机"
                  value={config.host}
                  onChange={(e) => update({ host: e.target.value })}
                  placeholder="127.0.0.1"
                  disabled={!config.enabled}
                  className="font-mono text-xs flex-1"
                />
              </Row>

              <Row label="端口">
                <Input
                  aria-label="端口"
                  value={config.port}
                  onChange={(e) =>
                    update({ port: e.target.value.replace(/\D/g, "") })
                  }
                  placeholder="7890"
                  disabled={!config.enabled}
                  className="font-mono text-xs w-32"
                  inputMode="numeric"
                />
              </Row>

              <Separator />

              <Row label="用户名">
                <Input
                  aria-label="用户名"
                  value={config.username}
                  onChange={(e) => update({ username: e.target.value })}
                  disabled={!config.enabled}
                  className="font-mono text-xs flex-1"
                  autoComplete="off"
                />
              </Row>

              <Row label="密码" align="input">
                <div className="flex flex-1 flex-col gap-1.5">
                  <Input
                    type="password"
                    aria-label="密码"
                    value={config.password}
                    onChange={(e) => update({ password: e.target.value })}
                    disabled={!config.enabled || loading}
                    className="font-mono text-xs"
                    placeholder={loading ? "正在从钥匙串读取…" : ""}
                    autoComplete="off"
                  />
                  {!loading && !passwordEdited && (
                    <SecretBadge stored={secretStored} kcOk={kcOk} hasPwd={!!config.password} />
                  )}
                </div>
              </Row>

              <Separator />

              <div className="space-y-2">
                <Label className="text-xs">不走代理（NO_PROXY）</Label>
                <Textarea
                  aria-label="不走代理"
                  value={config.noProxy}
                  onChange={(e) => update({ noProxy: e.target.value })}
                  placeholder={DEFAULT_PROXY.noProxy}
                  disabled={!config.enabled}
                  rows={2}
                  className="font-mono text-xs"
                />
              </div>
              {config.enabled && !validEndpoint && <p className="text-xs text-warn">请填写主机和 1–65535 的端口。</p>}
            </fieldset>
          </SettingsCard>

          <SettingsCard className="space-y-3">
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <Label className="text-sm">测试连接</Label>
              </div>
              <Button
                size="sm"
                onClick={runTest}
                disabled={!canTest}
                title={!canTest ? "需先启用代理并填写主机/端口" : undefined}
              >
                {test.kind === "running" ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : (
                  <PlugZap className="size-3.5" />
                )}
                {test.kind === "running" ? "测试中…" : "测试"}
              </Button>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Label className="text-xs text-muted-foreground">目标</Label>
              <Select
                aria-label="测试目标"
                value={target}
                onChange={(e) => { setTarget(e.target.value); setTest({ kind: "idle" }) }}
                options={TEST_TARGETS}
                disabled={test.kind === "running"}
                triggerClassName="max-w-[260px]"
              />
            </div>
            {test.kind === "done" && (
              <div
                className={
                  test.ok
                    ? "flex items-start gap-2 rounded-md border border-connected/30 bg-connected/10 p-3 text-xs"
                    : "flex items-start gap-2 rounded-md border border-destructive/30 bg-destructive/5 p-3 text-xs"
                }
              >
                {test.ok ? (
                  <CheckCircle2 className="size-4 shrink-0 text-connected" />
                ) : (
                  <XCircle className="size-4 shrink-0 text-destructive" />
                )}
                <div className="min-w-0 space-y-0.5">
                  <div className={test.ok ? "text-connected" : "text-destructive"}>
                    {test.message}
                  </div>
                  <div className="font-mono text-[12px] text-muted-foreground">
                    {test.target} · {test.latency} ms
                    {test.status !== null && ` · HTTP ${test.status}`}
                  </div>
                </div>
              </div>
            )}
          </SettingsCard>
      </SettingsSectionBody>

      <SettingsSectionFooter>
        <Button onClick={save} disabled={!dirty || saving || loading || (config.enabled && !validEndpoint)}>
          {saving ? <Loader2 className="animate-spin" /> : <Save />}
          {saving ? "保存中…" : "保存代理"}
        </Button>
        {dirty && <span className="text-xs text-warn">有未保存的修改</span>}
      </SettingsSectionFooter>

      <ConfirmDialog
        open={confirmCleanup}
        onOpenChange={setConfirmCleanup}
        title="清理 settings.json 中的代理变量"
        confirmText={cleanupBusy ? "清理中…" : "清理"}
        description={
          <span>
            将从 <code className="font-mono">~/.claude/settings.json</code> 的 <code className="font-mono">env</code> 中删除以下字段：
            <span className="mt-2 block space-y-0.5 font-mono text-[12px] text-foreground/85">
              {conflicts.map((c) => (
                <span key={c.key} className="block break-all">
                  {c.key}
                </span>
              ))}
            </span>
            <span className="mt-2 block">其他 env 字段保留。该改动会立刻写盘，下次启动会话生效。</span>
          </span>
        }
        onConfirm={handleCleanupConflicts}
      />
    </SettingsSection>
  )
}

function Row({
  label,
  children,
  align = "center"
}: {
  label: string
  children: React.ReactNode
  align?: "center" | "input"
}) {
  return (
    <div className={`flex gap-3 ${align === "input" ? "items-start" : "items-center"}`}>
      <Label className={`w-16 text-xs shrink-0 ${align === "input" ? "flex h-9 items-center" : ""}`}>
        {label}
      </Label>
      {children}
    </div>
  )
}

function SecretBadge({
  stored,
  kcOk,
  hasPwd
}: {
  stored: SecretStorage
  kcOk: boolean | null
  hasPwd: boolean
}) {
  if (!hasPwd) {
    return (
      <span className="text-[12px] text-muted-foreground">
        留空表示无需认证
      </span>
    )
  }
  if (stored === "localstorage" || (kcOk === false && stored !== "keychain")) {
    return (
      <Badge variant="warn" className="font-sans">
        <ShieldAlert className="size-3" />
        明文存储 · 钥匙串不可用
      </Badge>
    )
  }
  if (stored === "keychain" || kcOk) {
    return (
      <Badge variant="success" className="font-sans">
        <KeyRound className="size-3" />
        系统钥匙串加密
      </Badge>
    )
  }
  return (
    <span className="text-[12px] text-muted-foreground">
      尚未保存到钥匙串，点击保存以加密
    </span>
  )
}

import { useCallback, useEffect, useState } from "react"
import { ExternalLink, GitBranch, RefreshCw, Save, Terminal } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import {
  claudeSettingsPath,
  githubCliStatus,
  type GithubCliStatus,
  openExternal,
  openPath,
  readClaudeMd,
  readClaudeSettings,
  writeClaudeMd,
  patchClaudeSettings
} from "@/lib/ipc"
import { buildProxyEnv, loadProxyAsync } from "@/lib/proxy"
import {
  SettingsSection,
  SettingsSectionBody,
  SettingsSectionHeader
} from "./layout"

interface GitSettings {
  attribution: boolean | "custom"
  includeGitInstructions: boolean
  prUrlTemplate: string
}

// 提交 / PR 指令：仅本地 store + 显式同步到 CLAUDE.md 的哨兵区段
const INSTR_KEY = "claudinal.git-instructions"
const COMMIT_SENTINEL_START = "<!-- CLAUDINAL:GIT_COMMIT_INSTRUCTIONS -->"
const COMMIT_SENTINEL_END = "<!-- /CLAUDINAL:GIT_COMMIT_INSTRUCTIONS -->"
const PR_SENTINEL_START = "<!-- CLAUDINAL:GIT_PR_INSTRUCTIONS -->"
const PR_SENTINEL_END = "<!-- /CLAUDINAL:GIT_PR_INSTRUCTIONS -->"

interface GitInstructions {
  commit: string
  pr: string
}

function loadInstructions(): GitInstructions {
  try {
    const raw = localStorage.getItem(INSTR_KEY)
    if (!raw) return { commit: "", pr: "" }
    const obj = JSON.parse(raw)
    return {
      commit: typeof obj?.commit === "string" ? obj.commit : "",
      pr: typeof obj?.pr === "string" ? obj.pr : ""
    }
  } catch {
    return { commit: "", pr: "" }
  }
}

function escapeRegex(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

function replaceSentinelBlock(
  body: string,
  start: string,
  end: string,
  contents: string
): string {
  const re = new RegExp(
    `\\n*${escapeRegex(start)}[\\s\\S]*?${escapeRegex(end)}\\n?`,
    "g"
  )
  const stripped = body.replace(re, "")
  if (!contents.trim()) return stripped.replace(/\s+$/, "") + "\n"
  const block = `${start}\n${contents.trim()}\n${end}`
  const head = stripped.replace(/\s+$/, "")
  return (head ? head + "\n\n" : "") + block + "\n"
}

function readGitSettings(data: Record<string, unknown>): GitSettings {
  const value = data.attribution
  let attribution: GitSettings["attribution"] = data.includeCoAuthoredBy !== false
  if (typeof value === "boolean") attribution = value
  else if (value !== undefined) {
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      throw new Error("attribution 应为布尔值或署名配置")
    }
    const { commit, pr } = value as Record<string, unknown>
    if ((commit !== undefined && typeof commit !== "string") || (pr !== undefined && typeof pr !== "string")) {
      throw new Error("attribution.commit 和 attribution.pr 必须是字符串")
    }
    // A switch cannot round-trip custom text or different commit/PR policies.
    attribution = commit === "" && pr === "" ? false
      : commit === undefined && pr === undefined ? true : "custom"
  }
  return {
    attribution,
    includeGitInstructions: data.includeGitInstructions !== false,
    prUrlTemplate: typeof data.prUrlTemplate === "string" ? data.prUrlTemplate : ""
  }
}

export function Git() {
  const [cur, setCur] = useState<GitSettings | null>(null)
  const [filePath, setFilePath] = useState("")
  const [loadError, setLoadError] = useState("")
  const [template, setTemplate] = useState("")
  const [saving, setSaving] = useState(false)
  const [gh, setGh] = useState<GithubCliStatus | null>(null)
  const [ghLoading, setGhLoading] = useState(false)

  const [instructions, setInstructions] = useState<GitInstructions>(() =>
    loadInstructions()
  )
  const [commitDirty, setCommitDirty] = useState(false)
  const [prDirty, setPrDirty] = useState(false)
  const [syncing, setSyncing] = useState(false)

  const load = useCallback(async () => {
    setLoadError("")
    try {
      setFilePath(await claudeSettingsPath("global"))
      const settings = readGitSettings(await readClaudeSettings("global") ?? {})
      setCur(settings)
      setTemplate(settings.prUrlTemplate)
    } catch (e) {
      setLoadError(String(e))
    }
  }, [])

  const loadGh = useCallback(async () => {
    setGhLoading(true)
    try {
      // 走 GUI 代理：socks5 由后端桥接成本地 HTTP CONNECT 代理后注入 gh 子进程
      let proxyEnv: Record<string, string> | undefined
      try {
        proxyEnv = buildProxyEnv(await loadProxyAsync())
      } catch {
        proxyEnv = undefined
      }
      setGh(await githubCliStatus(proxyEnv))
    } catch (e) {
      setGh({
        installed: false,
        path: null,
        version: null,
        authenticated: false,
        user: null,
        message: String(e)
      })
    } finally {
      setGhLoading(false)
    }
  }, [])

  useEffect(() => {
    load()
    loadGh()
  }, [load, loadGh])

  const save = async (patch: Record<string, unknown>) => {
    setSaving(true)
    try {
      const saved = readGitSettings(await patchClaudeSettings("global", patch))
      setCur(saved)
      if ("prUrlTemplate" in patch) setTemplate(saved.prUrlTemplate)
    } catch (e) {
      toast.error(`保存失败: ${String(e)}`)
    } finally {
      setSaving(false)
    }
  }

  const syncBlock = async (kind: "commit" | "pr") => {
    const setDirtyFlag = kind === "commit" ? setCommitDirty : setPrDirty
    const start = kind === "commit" ? COMMIT_SENTINEL_START : PR_SENTINEL_START
    const end = kind === "commit" ? COMMIT_SENTINEL_END : PR_SENTINEL_END
    const contents = kind === "commit" ? instructions.commit : instructions.pr
    setSyncing(true)
    try {
      const body = await readClaudeMd("global")
      const next = replaceSentinelBlock(body, start, end, contents)
      await writeClaudeMd("global", next)
      setDirtyFlag(false)
      try {
        localStorage.setItem(INSTR_KEY, JSON.stringify({ ...loadInstructions(), [kind]: contents }))
      } catch (e) {
        toast.warning(`CLAUDE.md 已更新，但本地副本保存失败：${String(e)}`)
        return
      }
      toast.success(
        contents.trim()
          ? "已同步到 ~/.claude/CLAUDE.md"
          : "已从 CLAUDE.md 移除该段"
      )
    } catch (e) {
      toast.error(`同步失败: ${String(e)}`)
    } finally {
      setSyncing(false)
    }
  }

  return (
    <SettingsSection>
      <SettingsSectionHeader
        icon={GitBranch}
        title="Git"
        actions={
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
        }
      />

      <SettingsSectionBody>
          <section className="overflow-hidden rounded-lg border bg-card">
            {loadError ? <div className="space-y-2 p-4">
              <div role="alert" className="text-sm text-destructive">读取失败：{loadError}</div>
              <Button size="sm" variant="outline" onClick={load}>重新读取</Button>
            </div> : !cur ? <div role="status" className="p-4 text-sm">读取中…</div> : <>
              {cur.attribution === "custom" ? (
                <div className="flex items-center justify-between gap-4 border-b px-5 py-4 text-sm">
                  提交与 PR 署名
                  <span className="text-xs text-muted-foreground">已在 settings.json 中自定义</span>
                </div>
              ) : <SwitchRow
                label="提交与 PR 署名"
                hint="在提交和拉取请求中标注 Claude Code"
                checked={cur.attribution}
                onChange={(enabled) => void save({
                  attribution: enabled ? { commit: null, pr: null } : { commit: "", pr: "" },
                  includeCoAuthoredBy: null
                })}
                disabled={saving}
              />}
              <SwitchRow
                label="内置 Git 指令"
                hint="使用 Claude Code 的提交和 PR 工作流程"
                checked={cur.includeGitInstructions}
                onChange={(includeGitInstructions) => void save({ includeGitInstructions })}
                disabled={saving}
              />
              <InputRow
                label="PR URL 模板"
                hint="未安装 gh 时使用，留空恢复默认"
                value={template} onChange={setTemplate}
                placeholder="https://github.com/{owner}/{repo}/compare/{base}...{branch}?expand=1"
                disabled={saving}
              />
              {template !== cur.prUrlTemplate && <div className="flex justify-end px-5 py-3">
                <Button onClick={() => void save({ prUrlTemplate: template.trim() || null })} disabled={saving} size="sm">
                  <Save />{saving ? "保存中…" : "保存模板"}
                </Button>
              </div>}
            </>}
          </section>

          <section className="overflow-hidden rounded-lg border bg-card">
            <div className="flex items-start justify-between gap-4 border-b px-5 py-4">
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <Terminal className="size-4 text-muted-foreground" />
                  <h3 className="text-sm font-semibold">GitHub CLI</h3>
                </div>
              </div>
              <Button
                variant="outline"
                size="sm"
                onClick={loadGh}
                disabled={ghLoading}
              >
                <RefreshCw className={ghLoading ? "size-3.5 animate-spin" : "size-3.5"} />
                刷新
              </Button>
            </div>
            <div className="space-y-2 px-5 py-4 text-sm">
              <StatusLine
                label="安装状态"
                value={ghLoading ? "检测中…" : gh?.installed ? "已安装" : "未安装"}
                tone={gh?.installed ? "ok" : "warn"}
              />
              {gh?.installed && <StatusLine
                label="认证状态"
                value={
                  gh?.authenticated
                    ? gh.user
                      ? `已登录为 ${gh.user}`
                      : "已认证"
                    : "未认证"
                }
                tone={gh?.authenticated ? "ok" : "warn"}
              />}
              {gh?.version && <StatusLine label="版本" value={gh.version} />}
              {gh?.path && <StatusLine label="路径" value={gh.path} mono />}
              {!ghLoading && gh?.installed && !gh.authenticated && <div className="flex flex-wrap items-center gap-2 pt-2">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    navigator.clipboard
                      .writeText("gh auth login")
                      .then(() => toast.success("命令已复制"))
                      .catch((e) => toast.error(String(e)))
                  }
                >
                  复制 gh auth login
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() =>
                    openExternal("https://cli.github.com/manual/gh_auth_login").catch((e) =>
                      toast.error(String(e))
                    )
                  }
                >
                  <ExternalLink className="size-3.5" />
                  认证文档
                </Button>
              </div>}
              {gh?.message && (
                <p className="text-xs text-muted-foreground">{gh.message}</p>
              )}
            </div>
          </section>

          <InstructionBlock
            title="提交指令"
            hint="同步到全局 CLAUDE.md"
            value={instructions.commit}
            onChange={(v) => {
              setInstructions((i) => ({ ...i, commit: v }))
              setCommitDirty(true)
            }}
            placeholder="添加 commit 信息指引…"
            dirty={commitDirty}
            busy={syncing}
            onSave={() => syncBlock("commit")}
          />

          <InstructionBlock
            title="PR 指令"
            hint="同步到全局 CLAUDE.md"
            value={instructions.pr}
            onChange={(v) => {
              setInstructions((i) => ({ ...i, pr: v }))
              setPrDirty(true)
            }}
            placeholder="添加 PR 指引…"
            dirty={prDirty}
            busy={syncing}
            onSave={() => syncBlock("pr")}
          />
      </SettingsSectionBody>
    </SettingsSection>
  )
}

function StatusLine({
  label,
  value,
  tone,
  mono
}: {
  label: string
  value: string
  tone?: "ok" | "warn"
  mono?: boolean
}) {
  const color =
    tone === "ok"
      ? "text-connected"
      : tone === "warn"
        ? "text-warn"
        : "text-foreground"
  return (
    <div className="flex min-w-0 items-center justify-between gap-4 text-xs">
      <span className="shrink-0 text-muted-foreground">{label}</span>
      <span className={`${color} min-w-0 truncate ${mono ? "font-mono" : ""}`} title={value}>
        {value}
      </span>
    </div>
  )
}

function SwitchRow({
  label,
  hint,
  checked,
  onChange,
  disabled
}: {
  label: string
  hint: string
  checked: boolean
  onChange: (v: boolean) => void
  disabled?: boolean
}) {
  return (
    <div className="flex items-center justify-between gap-4 border-b px-5 py-4 last:border-b-0">
      <div className="min-w-0">
        <Label className="text-sm">{label}</Label>
        <div className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
          {hint}
        </div>
      </div>
      <Switch aria-label={label} checked={checked} onCheckedChange={onChange} disabled={disabled} />
    </div>
  )
}

function InputRow({
  label,
  hint,
  value,
  onChange,
  placeholder,
  disabled
}: {
  label: string
  hint: string
  value: string
  onChange: (v: string) => void
  placeholder?: string
  disabled?: boolean
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-4 border-b px-5 py-4 last:border-b-0">
      <div className="min-w-0 flex-1 basis-[200px]">
        <Label className="text-sm">{label}</Label>
        <div className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
          {hint}
        </div>
      </div>
      <Input
        aria-label={label}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        disabled={disabled}
        className="w-full max-w-[320px] font-mono text-xs"
      />
    </div>
  )
}

function InstructionBlock({
  title,
  hint,
  value,
  onChange,
  placeholder,
  dirty,
  busy,
  onSave
}: {
  title: string
  hint: string
  value: string
  onChange: (v: string) => void
  placeholder: string
  dirty: boolean
  busy: boolean
  onSave: () => void
}) {
  return (
    <section className="space-y-2">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <h3 className="text-sm font-semibold">{title}</h3>
          <p className="mt-0.5 text-xs text-muted-foreground">{hint}</p>
        </div>
        <Button
          onClick={onSave}
          disabled={!dirty || busy}
          size="sm"
          variant="outline"
        >
          <Save className="size-3.5" />
          保存
        </Button>
      </div>
      <Textarea
        aria-label={title}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        disabled={busy}
        rows={6}
        className="text-sm"
      />
    </section>
  )
}

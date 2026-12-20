import { emitSettingsBus } from "@/lib/settingsBus"

const KEY = "claudinal.settings"

export const DEFAULT_PERMISSION_MCP_TOOL =
  "mcp__claudinal_permission__approval_prompt"

export const DEFAULT_PERMISSION_MCP_CONFIG = `{
  "mcpServers": {
    "claudinal_permission": {
      "command": "\${CLAUDINAL_EXE}",
      "args": ["--permission-mcp-server"]
    }
  }
}`

export interface AppSettings {
  // 常规：自动检查更新与默认权限模式（应用级偏好，会话级覆盖在 Composer）
  autoCheckUpdate: boolean
  defaultPermissionMode: "default" | "acceptEdits" | "plan" | "bypassPermissions" | "fullAccess"
  // 权限 MCP 工具（可选）：开启后由 MCP server 接管 control_request
  permissionMcpEnabled: boolean
  permissionPromptTool: string
  permissionMcpConfig: string
  // 高频 slash 命令 pin（不带 / 前缀，与 system/init.slash_commands 一致）
  pinnedSlash: string[]
  // 会话完成通知：未在查看的会话完成时发系统通知，并在任务栏图标显示未读数
  completionNotify: boolean
  // CLI 后续输入建议可能增加请求/用量；默认关闭，仅影响后续进程启动。
  promptSuggestionsEnabled?: boolean
  // 电脑使用：开启后新会话注入按需工具，具体应用仍逐个授权；默认关闭。
  computerUseEnabled?: boolean
  // CLI -p 不生成会话标题；开启后首轮结束时用小模型生成一次，失败回退首条提问。
  autoSessionTitle?: boolean
  // 流式回复逐字渐显；系统开启「减弱动态效果」时由 CSS 自动停用。
  streamReveal?: boolean
  // 临时对话（不绑定项目）的工作目录；空串表示默认 `<安装目录>/.claudinal/chats`。
  scratchDir?: string
}

export const DEFAULT_SETTINGS: AppSettings = {
  autoCheckUpdate: true,
  defaultPermissionMode: "default",
  permissionMcpEnabled: false,
  permissionPromptTool: DEFAULT_PERMISSION_MCP_TOOL,
  permissionMcpConfig: DEFAULT_PERMISSION_MCP_CONFIG,
  pinnedSlash: [],
  completionNotify: false,
  promptSuggestionsEnabled: false,
  computerUseEnabled: false,
  autoSessionTitle: true,
  streamReveal: true,
  scratchDir: ""
}

export function loadSettings(): AppSettings {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return { ...DEFAULT_SETTINGS, pinnedSlash: [] }
    const obj = JSON.parse(raw)
    if (obj && typeof obj === "object" && !Array.isArray(obj)) {
      const merged = { ...DEFAULT_SETTINGS, ...(obj as Partial<AppSettings>) }
      // 字段类型护栏：旧版本 / 手改 localStorage 时可能写错
      if (!Array.isArray(merged.pinnedSlash)) merged.pinnedSlash = []
      else merged.pinnedSlash = merged.pinnedSlash.filter((s) => typeof s === "string")
      merged.promptSuggestionsEnabled = merged.promptSuggestionsEnabled === true
      merged.computerUseEnabled = merged.computerUseEnabled === true
      merged.autoSessionTitle = merged.autoSessionTitle !== false
      merged.streamReveal = merged.streamReveal !== false
      merged.scratchDir = typeof merged.scratchDir === "string" ? merged.scratchDir : ""
      return merged
    }
  } catch {
    // ignore
  }
  return { ...DEFAULT_SETTINGS, pinnedSlash: [] }
}

export function saveSettings(patch: Partial<AppSettings>): AppSettings {
  const settings = { ...loadSettings(), ...patch }
  localStorage.setItem(KEY, JSON.stringify(settings))
  emitSettingsBus("settings")
  return settings
}

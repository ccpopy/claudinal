import { SubmissionFooter, hasSubmissionFooter, type SubmissionActions } from "./SubmittedInputActions"
import { deliveryLabel, type DeliveryState } from "@/lib/submission"
import { parseCommand } from "@/lib/commandRegistry"
import { checkpointMessageId } from "@/lib/checkpoints"
import { RetryButton } from "./RetryButton"
import { CommandChip } from "./CommandChip"
import { useEffect, useState } from "react"
import {
  AlertTriangle,
  CheckCircle2,
  Info,
  CircleAlert,
  CircleStop,
  Clock,
  Cog,
  CornerDownRight,
  DollarSign,
  FileWarning,
  Gauge,
  Loader2,
  MoreHorizontal,
  RotateCcw,
  ShieldAlert,
  Timer,
  Webhook,
  type LucideIcon
} from "lucide-react"
import { Badge } from "@/components/ui/badge"
import { cn, formatRunDuration } from "@/lib/utils"
import type { UIEntry, UIMessage } from "@/types/ui"
import { BlockView, ExpandableRow, CodeBlock, MessageTime } from "./MessageBlocks"
import { CopyButton } from "./CopyButton"
import { Button } from "./ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "./ui/dropdown-menu"

interface Props {
  submissionActions?: SubmissionActions
  onOpenPermissions?: () => void
  onRewindMessage?: (message: UIMessage) => void
  entry: UIEntry
  cwd?: string | null
  onRetryMessage?: (messageId: string) => void | Promise<void>
  retryableMessageIds?: ReadonlySet<string>
  /** 当前会话可用的 slash 命令；用户消息仅对其中的命令显示命令 chip */
  slashCommands?: readonly string[]
}

export function MessageCard({
  submissionActions,
  entry,
  onOpenPermissions,
  onRewindMessage,
  cwd,
  onRetryMessage,
  retryableMessageIds,
  slashCommands
}: Props) {
  if (entry.kind === "message") {
    return (
      <MessageView
        submissionActions={submissionActions}
        onRewindMessage={onRewindMessage}
        msg={entry}
        cwd={cwd}
        slashCommands={slashCommands}
        onRetryMessage={onRetryMessage}
        retryableMessageIds={retryableMessageIds}
      />
    )
  }
  if (entry.kind === "system_init") return <SystemInitView e={entry} />
  if (entry.kind === "activity") return <BlockView role="assistant" block={{ type: "activity", activity: entry }} cwd={cwd} />
  if (entry.kind === "skill_load") return <BlockView role="assistant" block={{ type: "skill_load", skill: entry }} cwd={cwd} />
  if (entry.kind === "system_status") {
    if (!entry.severity) return null
    const warning = entry.severity === "warning"
    return <div role={warning ? "alert" : "status"} className={cn("flex items-center gap-2 break-words text-xs", warning ? "text-warn" : "text-muted-foreground")}>
      {warning && <AlertTriangle className="size-3.5 shrink-0" />}
      {entry.status}
    </div>
  }
  if (entry.kind === "result") return <ResultView e={entry} onOpenPermissions={onOpenPermissions} />
  if (entry.kind === "rate_limit") return null
  if (entry.kind === "hook") return <HookEventView e={entry} />
  if (entry.kind === "stderr") {
    return <SimpleRow label="stderr" tone="error" content={entry.line} />
  }
  if (entry.kind === "raw") {
    return <SimpleRow label="raw" content={entry.line ?? ""} />
  }
  return null
}

function MessageView({
  submissionActions,
  onRewindMessage,
  msg,
  cwd,
  slashCommands,
  onRetryMessage,
  retryableMessageIds
}: {
  submissionActions?: SubmissionActions
  onRewindMessage?: (message: UIMessage) => void
  msg: UIMessage
  cwd?: string | null
  slashCommands?: readonly string[]
  onRetryMessage?: (messageId: string) => void | Promise<void>
  retryableMessageIds?: ReadonlySet<string>
}) {
  if (msg.blocks.length === 0 && msg.streaming) {
    return (
      <div className="flex items-center gap-2 text-sm text-muted-foreground">
        <Loader2 className="size-3.5 animate-spin" />
        <span>思考中…</span>
      </div>
    )
  }
  if (msg.role === "user") {
    return (
      <UserMessageView
        submissionActions={submissionActions}
        onRewindMessage={onRewindMessage}
        msg={msg}
        cwd={cwd}
        slashCommands={slashCommands}
        onRetry={
          onRetryMessage && retryableMessageIds?.has(msg.id)
            ? () => onRetryMessage?.(msg.id)
            : undefined
        }
      />
    )
  }
  if (msg.apiError) return <ApiErrorMessageView msg={msg} />
  // Completion time belongs to the reply as a whole: only its last text block shows it.
  const lastTextIndex = msg.blocks.reduce((last, block, index) => block.type === "text" && block.text ? index : last, -1)
  const completedAt = msg.streaming ? undefined : msg.stopTs ?? msg.ts
  return (
    <div className="flex flex-col gap-2 items-stretch">
      {msg.blocks.map((b, i) => (
        <BlockView
          key={i}
          role={msg.role}
          block={b}
          imageGallery={msg.blocks}
          cwd={cwd}
          timestamp={i === lastTextIndex ? completedAt : undefined}
        />
      ))}
    </div>
  )
}

/**
 * 用户消息：附件与图片在上、文字气泡在下，全部右对齐；
 * 开头的 slash 命令渲染成与输入框一致的行内 chip；
 * 投递状态只在「未完成 / 异常」时以气泡下方小字出现，正常送达不打扰。
 */
function UserMessageView({ msg, cwd, slashCommands, onRetry, submissionActions, onRewindMessage }: {
  submissionActions?: SubmissionActions
  onRewindMessage?: (message: UIMessage) => void
  msg: UIMessage
  cwd?: string | null
  slashCommands?: readonly string[]
  onRetry?: () => void | Promise<void>
}) {
  const [showPendingLabel, setShowPendingLabel] = useState(false)
  useEffect(() => { setShowPendingLabel(false); const timer = setTimeout(() => setShowPendingLabel(true), 400); return () => clearTimeout(timer) }, [msg.attemptId])
  const textBlocks = msg.blocks.filter((b) => b.type === "text" && b.text)
  const images = msg.blocks.filter((b) => b.type === "image")
  const others = msg.blocks.filter((b) => b.type !== "text" && b.type !== "image")
  const original = msg.rawText ?? textBlocks.map((b) => b.text ?? "").join("\n")
  const text = textBlocks.map((b) => b.text ?? "").join("\n")
  // 只有当前会话确认存在的命令才显示成 chip，"/tmp 看下日志" 之类保持原文
  const parsed = parseCommand(text)
  const command = parsed && slashCommands?.includes(parsed.name) ? parsed : null
  const body = command ? command.arguments : text
  const guide = msg.delivery === "guide"
  const delivery = msg.deliveryState
  const guideStatus = guide && (text || (!images.length && !others.length)) && delivery
    ? GUIDE_STATUS[delivery] : undefined
  const status = delivery && !guideStatus ? DELIVERY_STATUS[delivery] : null
  const footer = hasSubmissionFooter(msg, submissionActions)
  return <div className="group/msg flex min-w-0 flex-col items-end gap-1.5">
    {others.length > 0 && <div className="flex max-w-[85%] flex-wrap justify-end gap-2 [&>*]:max-w-full">
      {others.map((block, index) => <BlockView key={index} role="user" block={block} variant="user" cwd={cwd} />)}
    </div>}
    {images.length > 0 && <div className={cn("flex max-w-[85%] flex-wrap justify-end gap-2", images.length === 1 && "[&_img]:max-h-48")}>
      {images.map((block, index) => <BlockView key={index} role="user" block={block} imageGallery={images} imageTile={images.length > 1} variant="user" cwd={cwd} />)}
    </div>}
    {(text || (guide && !images.length && !others.length)) && <div className={cn(
      "min-w-0 max-w-[85%] rounded-2xl px-3.5 py-2 text-sm leading-relaxed text-foreground",
      guide ? "border border-primary/25 bg-primary/5" : "bg-muted"
    )}>
      {guide && <div className="mb-1 flex items-center gap-1 text-xs font-medium text-primary">
        <CornerDownRight className="size-3.5" aria-hidden />引导
        {guideStatus && <span role="status" className="ml-1 font-normal text-muted-foreground">{guideStatus}</span>}
      </div>}
      <div className="whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
        {command && <CommandChip command={command.rawToken} className={cn("-my-0.5", body && "mr-1.5")} />}
        {body}
      </div>
    </div>}
    {msg.submissionPendingNames?.length && !footer ? <p className="flex items-center gap-1 px-1 text-[12px] text-muted-foreground">
      <Loader2 className="size-3 shrink-0 animate-spin" aria-hidden />附件准备中：{msg.submissionPendingNames.join("、")}
    </p> : null}
    {footer && submissionActions
      ? <SubmissionFooter message={msg} actions={submissionActions} />
      : status && (delivery !== "preparing" || showPendingLabel) && <p role="status" className={cn("flex items-center gap-1 px-1 text-[12px]", status.tone === "error" ? "text-destructive" : "text-muted-foreground")}>
        <status.icon className={cn("size-3 shrink-0", status.spin && "animate-spin")} aria-hidden />
        {deliveryLabel[delivery!]}
      </p>}
    <div className="flex items-center gap-0.5 opacity-0 transition-opacity group-hover/msg:opacity-100 group-has-[:focus-visible]/msg:opacity-100">
      <MessageTime ts={msg.ts} />
      {onRetry && (!submissionActions?.payload(msg.id) || msg.deliveryState === "responded" || msg.deliveryState === "acknowledged") && <RetryButton onRetry={onRetry} ariaLabel={delivery === "failed" ? "重新发送未送达输入" : "在新分支重新执行"} />}
      {original && <CopyButton text={original} ariaLabel="复制原始输入" label="原始输入已复制" />}
      {onRewindMessage && checkpointMessageId(msg) && <DropdownMenu>
        <DropdownMenuTrigger asChild><Button type="button" variant="ghost" size="icon" className="size-7 text-muted-foreground" aria-label="消息文件操作"><MoreHorizontal className="size-3.5" /></Button></DropdownMenuTrigger>
        <DropdownMenuContent align="end"><DropdownMenuItem onSelect={() => onRewindMessage(msg)}><RotateCcw className="size-4" />回退本次及之后的受支持文件修改</DropdownMenuItem></DropdownMenuContent>
      </DropdownMenu>}
    </div>
  </div>
}

/** 已确认 / 已响应属于正常态，不展示；其余状态给出图标与语气。 */
const GUIDE_STATUS: Partial<Record<DeliveryState, string>> = {
  writing: "正在发送",
  awaiting_ack: "等待读取",
  acknowledged: "已接收"
}

const DELIVERY_STATUS: Partial<Record<DeliveryState, { icon: LucideIcon; tone: "muted" | "error"; spin?: boolean }>> = {
  preparing: { icon: Clock, tone: "muted" },
  needs_confirmation: { icon: Info, tone: "muted" },
  paused: { icon: Clock, tone: "muted" },
  cancelled: { icon: CircleStop, tone: "muted" },
  queued: { icon: Clock, tone: "muted" },
  writing: { icon: Loader2, tone: "muted", spin: true },
  awaiting_ack: { icon: Loader2, tone: "muted", spin: true },
  failed: { icon: CircleAlert, tone: "error" },
  delivery_unknown: { icon: CircleAlert, tone: "error" }
}

/** API 错误消息卡：isApiErrorMessage 的 assistant 消息，按错误形态渲染而非普通 markdown。 */
function ApiErrorMessageView({ msg }: { msg: UIMessage }) {
  const rawText = msg.blocks
    .filter((b) => b.type === "text" && b.text)
    .map((b) => b.text)
    .join("\n")
    .trim()
  const text = rawText || "上游未返回可显示的错误详情。"
  return (
    <div className="self-start w-full max-w-full overflow-hidden rounded-lg border border-destructive/30 bg-destructive/5">
      <div className="flex items-center gap-1.5 border-b border-destructive/20 px-3 py-1.5 text-xs font-medium text-destructive">
        <AlertTriangle className="size-3.5 shrink-0" />
        <span>请求失败</span>
        <CopyButton
          text={text}
          ariaLabel="复制错误信息"
          label="错误信息已复制"
          className="ml-auto -mr-1"
        />
      </div>
      <div className="px-3 py-2 text-[13px] leading-relaxed text-foreground/90 whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
        {text}
      </div>
    </div>
  )
}

function SimpleRow({
  label,
  tone,
  content
}: {
  label: string
  tone?: "error"
  content: string
}) {
  const [open, setOpen] = useState(false)
  return (
    <ExpandableRow
      open={open}
      onToggle={() => setOpen(!open)}
      icon={tone === "error" ? AlertTriangle : FileWarning}
      label={label}
      tone={tone}
    >
      <CodeBlock>{content}</CodeBlock>
    </ExpandableRow>
  )
}

function SystemInitView({
  e
}: {
  e: Extract<UIEntry, { kind: "system_init" }>
}) {
  const [open, setOpen] = useState(false)
  return (
    <ExpandableRow
      open={open}
      onToggle={() => setOpen(!open)}
      icon={Cog}
      label={`会话开始${e.model ? ` ${e.model}` : ""}`}
    >
      <div className="flex flex-col gap-1.5 text-muted-foreground">
        {e.requestedModel && e.requestedModel !== e.model && <div className="text-xs">请求模型：{e.requestedModel} · CLI 报告：{e.model ?? "待确认"}</div>}
        {e.cwd && <div className="font-mono break-all text-[12px]">{e.cwd}</div>}
        <div className="flex flex-wrap gap-1">
          {e.permissionMode && (
            <Badge variant="outline" className="text-[12px]">
              perm: {e.permissionMode}
            </Badge>
          )}
          {e.outputStyle && (
            <Badge variant="outline" className="text-[12px]">
              style: {e.outputStyle}
            </Badge>
          )}
          {e.fastModeState && (
            <Badge variant="outline" className="text-[12px]">
              fast: {e.fastModeState}
            </Badge>
          )}
          {e.version && (
            <Badge variant="outline" className="text-[12px]">
              v{e.version}
            </Badge>
          )}
        </div>
        {e.mcpServers.length > 0 && (
          <div className="flex flex-wrap gap-1">
            {e.mcpServers.map((m) => (
              <Badge
                key={m.name}
                variant={
                  m.status === "connected"
                    ? "success"
                    : m.status === "needs-auth"
                      ? "warn"
                      : "outline"
                }
                className="text-[12px]"
              >
                {m.name} · {m.status}
              </Badge>
            ))}
          </div>
        )}
      </div>
    </ExpandableRow>
  )
}

interface PermissionDenial {
  tool_name?: string
  tool_input?: Record<string, unknown>
  tool_use_id?: string
}

function ResultView({ e, onOpenPermissions }: { onOpenPermissions?: () => void; e: Extract<UIEntry, { kind: "result" }> }) {
  const background = e.originKind === "task-notification" || e.originKind === "auto-continuation"
  const continuation = !!e.continuationInputIds?.length
  const denials = (e.permissionDenials as PermissionDenial[] | undefined) ?? []
  const interrupted = e.terminalReason === "interrupted"
  const failed =
    !interrupted && (e.isError === true || e.terminalReason === "api_error")
  // 失败时优先展示 error 字段详情；历史 sidecar 的 api_error 可能只有
  // result 文本，此时回退展示它。实时路径已有 assistant 错误卡时通常不重复。
  const fallbackErrorDetail =
    e.terminalReason === "api_error" && !e.hasApiErrorMessage
      ? (e.result ?? "").trim()
      : ""
  const errorDetail = failed ? (e.error ?? fallbackErrorDetail).trim() : ""
  const truncated =
    !failed &&
    !interrupted &&
    (e.stopReason === "max_tokens" || e.terminalReason === "max_tokens")
  return (
    <div className="flex flex-col gap-1.5 pt-1">
      <div
        className={cn(
          "flex flex-wrap items-center gap-3 text-xs",
          failed
            ? "text-destructive"
            : truncated
              ? "text-warn"
              : "text-muted-foreground"
        )}
      >
        {failed ? (
          <AlertTriangle className="size-3.5" />
        ) : truncated ? (
          <AlertTriangle className="size-3.5" />
        ) : interrupted ? (
          <CircleStop className="size-3.5" />
        ) : background || continuation ? (
          <CornerDownRight className="size-3.5" />
        ) : (
          <CheckCircle2 className="size-3.5" />
        )}
        <span title={failed && e.subtype !== "success" ? e.subtype : undefined}>
          {failed
            ? "执行失败"
            : truncated
              ? "已截断"
              : interrupted
                ? "已取消"
                : continuation
                  ? "阶段结束"
                  : background
                    ? "后台响应结束"
                    : "本轮完成"}
        </span>
        {typeof e.turnCostUsd === "number" && (
          <span className="inline-flex items-center gap-1" title="本轮估算费用（美元）">
            <DollarSign className="size-3" />
            {e.turnCostUsd.toFixed(4)}
          </span>
        )}
        {typeof e.durationMs === "number" && (
          <span className="inline-flex items-center gap-1">
            <Timer className="size-3" />
            {formatRunDuration(e.durationMs)}
          </span>
        )}
        {typeof e.numTurns === "number" && (
          <span className="inline-flex items-center gap-1">
            <Gauge className="size-3" />
            {e.numTurns} 轮
          </span>
        )}
      </div>
      {errorDetail && (
        <div className="max-w-full rounded-md border border-destructive/25 bg-destructive/5 px-2.5 py-1.5 text-xs leading-relaxed text-destructive/90 break-words [overflow-wrap:anywhere]">
          {errorDetail}
        </div>
      )}
      {truncated && (
        <div className="inline-flex items-center gap-1.5 text-xs text-warn">
          <AlertTriangle className="size-3.5" />
          输出达到 max_tokens 上限，内容可能被截断；发送「继续」可让模型接着写。
        </div>
      )}
      {denials.length > 0 && <PermissionDenialList denials={denials} onOpenPermissions={onOpenPermissions} />}
    </div>
  )
}

function PermissionDenialList({ denials, onOpenPermissions }: { denials: PermissionDenial[]; onOpenPermissions?: () => void }) {
  const [open, setOpen] = useState(true)
  return (
    <ExpandableRow
      open={open}
      onToggle={() => setOpen(!open)}
      icon={ShieldAlert}
      label={`权限被拒 ${denials.length} 个工具`}
      tone="error"
    >
      <div className="space-y-1.5">
        {denials.map((d, i) => (
          <DenialRow key={d.tool_use_id ?? i} d={d} />
        ))}
        <div className="text-[12px] text-muted-foreground">
          检查当前权限配置及拒绝原因，确认后再重试。
          {onOpenPermissions && <button type="button" className="ml-2 text-primary underline" onClick={onOpenPermissions}>打开权限设置</button>}
        </div>
      </div>
    </ExpandableRow>
  )
}

function DenialRow({ d }: { d: PermissionDenial }) {
  const name = d.tool_name ?? "?"
  const input = d.tool_input ?? {}
  const cmd = (input.command as string) ?? null
  const fp = (input.file_path as string) ?? (input.path as string) ?? null
  const summary = cmd ?? fp ?? JSON.stringify(input).slice(0, 120)

  return (
    <div className="rounded-md border border-destructive/30 bg-destructive/5 px-2 py-1.5 text-xs space-y-1">
      <div className="flex items-center justify-between gap-2">
        <div className="font-mono text-destructive">{name}</div>
      </div>
      <div className="font-mono break-all text-foreground/80">{summary}</div>
    </div>
  )
}

function HookEventView({ e }: { e: Extract<UIEntry, { kind: "hook" }> }) {
  const [open, setOpen] = useState(false)
  return (
    <ExpandableRow
      open={open}
      onToggle={() => setOpen(!open)}
      icon={Webhook}
      label={`hook ${e.hookEventName ?? "event"}${e.toolName ? ` ${e.toolName}` : ""}`}
    >
      <CodeBlock>{JSON.stringify(e.raw, null, 2)}</CodeBlock>
    </ExpandableRow>
  )
}

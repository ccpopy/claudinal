import { useState } from "react"
import { CircleGauge, RefreshCw } from "lucide-react"
import { Popover } from "radix-ui"
import { compactTokens, type LiveContextUsage } from "@/lib/contextUsage"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { buildCompactCommand, type CompactBoundary, type ContextUsageSummary } from "@/lib/agentFeatures"

export interface AgentFeaturesPanelProps {
  usage?: LiveContextUsage | null
  context?: ContextUsageSummary | null
  contextCapability?: "supported" | "unsupported" | "unknown"
  contextLoading?: boolean
  contextError?: string | null
  onRefreshContext?: () => void
  compactBoundary?: CompactBoundary | null
  compactSupported?: boolean
  compacting?: boolean
  busy?: boolean
  onCompact?: (rawCommand: string) => void
  onOpenHistory?: (boundary: CompactBoundary) => void
}

export function AgentFeaturesPanel({
  usage, context, contextCapability, contextLoading, contextError, onRefreshContext,
  compactBoundary, compactSupported, compacting, busy, onCompact, onOpenHistory
}: AgentFeaturesPanelProps) {
  const [instructions, setInstructions] = useState("")
  const value = usage?.percent !== undefined ? `${usage.percent}%` : usage ? compactTokens(usage.usedTokens) : ""
  const count = (tokens: number) => tokens.toLocaleString("zh-CN")
  const detail = usage && `${count(usage.usedTokens)}${usage.contextWindow ? ` / ${count(usage.contextWindow)}` : ""} tokens`
  const canCompact = compactSupported && !busy && !compacting
  return <Popover.Root>
    <Popover.Trigger asChild>
      <button type="button" aria-label={`上下文 ${value}，查看与压缩`} title={`上下文与压缩${detail ? ` · ${detail}` : ""}`}
        className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-1.5 text-xs tabular-nums text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring">
        {contextLoading ? <RefreshCw aria-label="正在查询上下文" className="size-3.5 animate-spin" />
          : <CircleGauge className="size-3.5" aria-hidden />}
        {compacting ? <span role="status">压缩中</span> : value || "上下文"}
      </button>
    </Popover.Trigger>
    <Popover.Portal>
      <Popover.Content align="end" side="top" sideOffset={8} collisionPadding={12} aria-label="上下文与压缩"
        className="z-50 max-h-[var(--radix-popover-content-available-height)] w-80 max-w-[calc(100vw-24px)] space-y-3 overflow-y-auto rounded-2xl border bg-popover p-3 text-xs text-popover-foreground shadow-lg">
        <div className="flex items-center justify-between">
          <span className="text-sm font-medium" title={context?.model}>上下文 {value}</span>
          {contextCapability === "supported" && onRefreshContext && <Button type="button" variant="ghost" size="icon"
            className="size-7" disabled={busy || contextLoading} aria-label="刷新上下文" title="刷新上下文" onClick={onRefreshContext}>
            <RefreshCw className={contextLoading ? "size-3.5 animate-spin" : "size-3.5"} />
          </Button>}
        </div>
        {contextError && <div role="alert" className="break-words text-destructive">查询失败：{contextError}</div>}
        {detail && <div className="space-y-1.5">
          {usage?.percent !== undefined && <div role="progressbar" aria-label="上下文用量" aria-valuenow={usage.percent} className="h-1.5 overflow-hidden rounded-full bg-muted">
            <div className="h-full rounded-full bg-primary" style={{ width: `${usage.percent}%` }} />
          </div>}
          <div className="text-muted-foreground">{detail} · {context?.usedTokens !== undefined ? "本地估算" : "上次请求"}</div>
        </div>}
        {!detail && !contextError && <div className="text-muted-foreground">{contextLoading ? "查询中…" : contextCapability === "unsupported" ? "当前 CLI 不支持上下文查询" : "暂无用量"}</div>}
        {context && <>
          {context.categories.length > 0 && <ul className="space-y-1 text-muted-foreground">
            {context.categories.filter((item) => context.windowKnown || item.kind === "used" || item.kind === "deferred").map((item, i) =>
              <li key={`${item.name}:${i}`} className="flex justify-between gap-3"><span>{item.name}</span><span>{count(item.tokens)}</span></li>)}
          </ul>}
          {context.isAutoCompactEnabled !== undefined && <div>自动压缩 · {context.isAutoCompactEnabled
            ? usage?.compactThreshold ? `${count(usage.compactThreshold)} tokens` : "开启" : "关闭"}</div>}
        </>}
        {onCompact && <div className="flex items-center gap-2 border-t pt-3">
          <Input aria-label="压缩时保留的工作重点" placeholder="保留重点（可选）" value={instructions}
            disabled={!canCompact} className="h-8 min-w-0 text-xs" onChange={(event) => setInstructions(event.target.value)} />
          <Button type="button" variant="outline" size="sm" disabled={!canCompact}
            title={!compactSupported ? "当前会话未提供 /compact" : undefined}
            onClick={() => onCompact(buildCompactCommand(instructions))}>
            {compacting ? "压缩中" : "立即压缩"}
          </Button>
        </div>}
        {compactBoundary && <div className="space-y-1 border-t pt-2">
          <div>{compactBoundary.trigger === "auto" ? "自动压缩" : "手动压缩"} · 压缩前 {count(compactBoundary.preTokens)}
            {compactBoundary.postTokens !== undefined && ` → ${count(compactBoundary.postTokens)}`} tokens
            {compactBoundary.durationMs !== undefined && ` · ${(compactBoundary.durationMs / 1000).toFixed(1)} 秒`}</div>
          {onOpenHistory && <button type="button" onClick={() => onOpenHistory(compactBoundary)} className="text-primary hover:underline">查看原始记录</button>}
        </div>}
      </Popover.Content>
    </Popover.Portal>
  </Popover.Root>
}

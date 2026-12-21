import { memo, useState } from "react"
import { Activity } from "lucide-react"
import { Popover } from "radix-ui"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { averageRate, type StreamSample } from "@/lib/streamMetrics"
import { formatRunDuration } from "@/lib/utils"
import { rateLabel, StreamTrend } from "./StreamTrend"

function RecentStreams({ samples, expanded = false }: { samples: readonly StreamSample[]; expanded?: boolean }) {
  const latest = samples[samples.length - 1]
  const ttft = latest.ttftMs
  const mean = averageRate(samples)
  const peak = Math.max(...samples.map((sample) => sample.rate ?? 0))
  const showTrend = samples.length > 1 && peak > 0
  return <div className="space-y-3 text-left text-xs tabular-nums">
    <div className="flex items-center justify-between gap-3">
      <span className="shrink-0 font-medium">本次运行</span>
      <span className="truncate text-muted-foreground" title={latest.model}>{latest.model}</span>
    </div>
    <div className="grid grid-cols-2 gap-3">
      <div>
        <div className="text-muted-foreground" title="从发送到收到首段文字、思考或工具参数">首响应 · TTFT</div>
        <div className="mt-0.5 text-base font-medium proportional-nums">{ttft === undefined ? "—" : formatRunDuration(ttft)}</div>
      </div>
      <div>
        <div className="text-muted-foreground" title="输出 Token ÷ 本条回复的生成时长（含思考）估算">最近输出</div>
        <div className="mt-0.5 text-base font-medium proportional-nums">{latest.rate === undefined ? "—" : rateLabel(latest.rate)}</div>
      </div>
    </div>
    {showTrend && <StreamTrend samples={samples} mean={mean} peak={peak} />}
    <dl className="grid grid-cols-[1fr_auto] gap-y-1.5 text-right [&_dt]:text-left [&_dt]:text-muted-foreground">
      {expanded && latest.cliTiming && <>
        <dt title="本轮开始到 CLI 发起首个请求">请求准备</dt><dd>{formatRunDuration(latest.cliTiming.prepareMs)}</dd>
        <dt title="发起请求到响应流打开">等待响应</dt><dd>{formatRunDuration(latest.cliTiming.waitForStreamMs)}</dd>
      </>}
      {latest.outputTokens !== undefined && <><dt>输出 Token</dt><dd>{latest.outputTokens.toLocaleString()}</dd></>}
      {latest.cachePercent !== undefined && !showTrend && <><dt>缓存命中</dt><dd>{latest.cachePercent.toFixed(1)}%</dd></>}
    </dl>
  </div>
}

const panel = "z-50 w-76 max-w-[calc(100vw-24px)] rounded-xl border bg-popover p-3 text-popover-foreground shadow-lg"

export const StreamSpeed = memo(function StreamSpeed({ samples }: { samples: readonly StreamSample[] }) {
  const [pinned, setPinned] = useState(false)
  if (!samples.length) return null
  const latest = samples[samples.length - 1]
  const label = latest.rate === undefined ? undefined : rateLabel(latest.rate)
  return <Popover.Root open={pinned} onOpenChange={setPinned}>
    <Tooltip>
      <Popover.Trigger asChild>
        {/* Restoring focus after Escape must not reopen the hover preview. */}
        <TooltipTrigger asChild onFocus={(event) => event.preventDefault()}>
          <button type="button" aria-label={label ? `输出统计，${label}` : "输出统计"}
            className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-1.5 text-xs tabular-nums text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring aria-expanded:bg-accent">
            <Activity className="size-3.5" aria-hidden />
            {label && <span className="hidden @[680px]:inline">{label}</span>}
          </button>
        </TooltipTrigger>
      </Popover.Trigger>
      {!pinned && <TooltipContent side="top" align="end" sideOffset={8} className={panel}>
        <RecentStreams samples={samples} />
      </TooltipContent>}
    </Tooltip>
    <Popover.Portal>
      <Popover.Content side="top" align="end" aria-label="输出统计" sideOffset={8} collisionPadding={12}
        // Opening should not land focus on the chart; Tab still reaches it for arrow-key review.
        onOpenAutoFocus={(event) => event.preventDefault()}
        className={`${panel} max-h-[var(--radix-popover-content-available-height)] overflow-y-auto`}>
        <RecentStreams samples={samples} expanded />
      </Popover.Content>
    </Popover.Portal>
  </Popover.Root>
})

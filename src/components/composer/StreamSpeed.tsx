import { memo, useState } from "react"
import { Activity } from "lucide-react"
import { Popover } from "radix-ui"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { averageRate, type StreamSample } from "@/lib/streamMetrics"
import { formatRunDuration } from "@/lib/utils"

const rateLabel = (rate: number) => `${rate.toFixed(1)} tok/s`

function RecentStreams({ samples, expanded = false }: { samples: readonly StreamSample[]; expanded?: boolean }) {
  const latest = samples[samples.length - 1]
  const ttft = latest.ttftMs
  const mean = averageRate(samples)
  const peak = Math.max(...samples.map((sample) => sample.rate ?? 0))
  const hasCache = samples.some((sample) => sample.cachePercent !== undefined)
  const width = 252 / samples.length
  return <div className="space-y-3 text-left text-xs tabular-nums">
    <div className="flex items-center justify-between gap-3">
      <span className="shrink-0 font-medium">本次运行</span>
      <span className="truncate text-muted-foreground" title={latest.model}>{latest.model}</span>
    </div>
    <div className="grid grid-cols-2 gap-3">
      <div>
        <div className="text-muted-foreground" title="从发送到收到首段文字、思考或工具参数">首响应 · TTFT</div>
        <div className="mt-0.5 text-base font-medium">{ttft === undefined ? "—" : formatRunDuration(ttft)}</div>
      </div>
      <div>
        <div className="text-muted-foreground" title="按流式内容间隔和输出 Token 估算">最近输出</div>
        <div className="mt-0.5 text-base font-medium">{latest.rate === undefined ? "—" : rateLabel(latest.rate)}</div>
      </div>
    </div>
    {samples.length > 1 && peak > 0 && <div className="rounded-lg bg-muted/60 px-2.5 py-2">
      <div className="flex items-center justify-between text-muted-foreground">
        <span>近 {samples.length} 次请求</span>
        <span className="flex items-center gap-1.5">
          <i className="size-2 rounded-sm bg-primary/75" />速度
          {hasCache && <><i className="ml-1 size-1.5 rounded-full bg-emerald-600 dark:bg-emerald-400" />缓存命中</>}
        </span>
      </div>
      <svg viewBox="0 0 252 58" className="my-1.5 block w-full" role="img" aria-label="近期输出速度和缓存命中率">
        {samples.map((sample, i) => {
          const x = width * (i + 0.5)
          const height = (sample.rate ?? 0) / peak * 50
          const bar = Math.min(16, width * 0.65)
          return <g key={i}>
            <title>{[sample.model, sample.rate && rateLabel(sample.rate), sample.cachePercent !== undefined && `缓存命中 ${sample.cachePercent.toFixed(1)}%`].filter(Boolean).join(" · ")}</title>
            {height > 0 && <rect x={x - bar / 2} y={54 - height} width={bar} height={height} rx={2}
              className={i === samples.length - 1 ? "fill-primary" : "fill-primary/50"} />}
            {sample.cachePercent !== undefined && <circle cx={x} cy={54 - sample.cachePercent * 0.5} r={2.5}
              className="fill-emerald-600 stroke-card dark:fill-emerald-400" />}
          </g>
        })}
      </svg>
      <div className="flex justify-between">
        {mean !== undefined && <span>平均 {rateLabel(mean)}</span>}
        <span>峰值 {rateLabel(peak)}</span>
      </div>
    </div>}
    <dl className="grid grid-cols-[1fr_auto] gap-y-1.5 text-right [&_dt]:text-left [&_dt]:text-muted-foreground">
      {expanded && latest.cliTiming && <>
        <dt title="本轮开始到 CLI 发起首个请求">请求准备</dt><dd>{formatRunDuration(latest.cliTiming.prepareMs)}</dd>
        <dt title="发起请求到响应流打开">等待响应</dt><dd>{formatRunDuration(latest.cliTiming.waitForStreamMs)}</dd>
      </>}
      {latest.outputTokens !== undefined && <><dt>输出 Token</dt><dd>{latest.outputTokens.toLocaleString()}</dd></>}
      {latest.cachePercent !== undefined && <><dt>缓存命中</dt><dd>{latest.cachePercent.toFixed(1)}%</dd></>}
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
        className={`${panel} max-h-[var(--radix-popover-content-available-height)] overflow-y-auto`}>
        <RecentStreams samples={samples} expanded />
      </Popover.Content>
    </Popover.Portal>
  </Popover.Root>
})

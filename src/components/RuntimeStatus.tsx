import { useEffect, useState } from "react"
import { runtimePhaseLabel, type LiveRuntimeSummary } from "@/lib/runtimeStatus"

export function RuntimeStatus({ summary }: { summary: LiveRuntimeSummary }) {
  const [now, setNow] = useState(Date.now)
  const working = summary.phase.kind !== "completed" && summary.phase.kind !== "retry"
  useEffect(() => {
    if (!working) return
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [working])
  const elapsed = Math.max(0, Math.floor((now - summary.phase.since) / 1000))
  const reviewWarning = summary.reviewState === "partial" ? "部分文件未纳入审查"
    : summary.reviewState === "unavailable" && summary.reviewReason && summary.reviewReason !== "尚未建立本轮文件审查" ? "文件审查不可用" : null
  if (!working && !reviewWarning) return null
  return <div className="mx-auto flex max-w-3xl flex-wrap items-center gap-x-3 gap-y-1 px-1 py-1 text-xs text-muted-foreground xl:max-w-4xl 2xl:max-w-5xl">
    {working && <span title={summary.phase.detail}>
      <span role="status">{runtimePhaseLabel[summary.phase.kind]}{summary.phase.detail && " · 状态待确认"}</span>
      {elapsed > 0 && <span className="ml-2 tabular-nums">{elapsed}s</span>}
    </span>}
    {reviewWarning && <span className="text-warn" title={summary.reviewReason ?? undefined}>{reviewWarning}</span>}
  </div>
}

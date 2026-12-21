import { useId, useRef, useState, type KeyboardEvent, type PointerEvent } from "react"
import type { StreamSample } from "@/lib/streamMetrics"
import { formatRunDuration } from "@/lib/utils"

export const rateLabel = (rate: number) => `${rate.toFixed(1)} tok/s`

type Point = { x: number; y: number }

const W = 260
const SPEED_H = 60
const CACHE_H = 18
const PAD_X = 5
const PAD_TOP = 7
// Speed leads in the theme indigo; cache is a quieter step of the same hue (its own labelled
// plot, so it needs no contrasting hue). Both keep >= 3:1 against the popover in each mode.
const SPEED_COLOR = "text-[#5b65f0] dark:text-[#7f8fff]"
const CACHE_COLOR = "text-[#7a83ee] dark:text-[#6a74cf]"

/** Monotone cubic (Fritsch–Carlson): smooth, but never overshoots below zero or past a peak. */
export function monotonePath(points: readonly Point[]): string {
  const n = points.length
  if (n === 0) return ""
  const head = `M${points[0].x},${points[0].y}`
  if (n === 1) return head
  const dx: number[] = []
  const slope: number[] = []
  for (let i = 0; i < n - 1; i++) {
    dx.push(points[i + 1].x - points[i].x)
    slope.push((points[i + 1].y - points[i].y) / dx[i])
  }
  const t = points.map((_, i) =>
    i === 0 ? slope[0] : i === n - 1 ? slope[n - 2] : slope[i - 1] * slope[i] <= 0 ? 0 : (slope[i - 1] + slope[i]) / 2
  )
  for (let i = 0; i < n - 1; i++) {
    if (slope[i] === 0) {
      t[i] = 0
      t[i + 1] = 0
      continue
    }
    const a = t[i] / slope[i]
    const b = t[i + 1] / slope[i]
    const s = a * a + b * b
    if (s > 9) {
      const k = 3 / Math.sqrt(s)
      t[i] = k * a * slope[i]
      t[i + 1] = k * b * slope[i]
    }
  }
  let d = head
  for (let i = 0; i < n - 1; i++) {
    const h = dx[i] / 3
    const p = points[i]
    const q = points[i + 1]
    d += ` C${p.x + h},${p.y + h * t[i]} ${q.x - h},${q.y - h * t[i + 1]} ${q.x},${q.y}`
  }
  return d
}

/**
 * Scale top for the speed plot. A single spike (e.g. a tiny burst) would flatten every
 * other request, so values above 3× the median are drawn clipped at the top with a marker;
 * the readout and peak still show the true number.
 */
export function speedScaleMax(rates: readonly number[]): { max: number; clipped: boolean } {
  const sorted = [...rates].sort((a, b) => a - b)
  const peak = sorted[sorted.length - 1] ?? 0
  const median = sorted.length ? sorted[Math.floor((sorted.length - 1) / 2)] : 0
  if (sorted.length >= 4 && median > 0 && peak > median * 3) {
    const inliers = sorted.filter((rate) => rate <= median * 3)
    return { max: inliers[inliers.length - 1] * 1.15, clipped: true }
  }
  return { max: peak * 1.1, clipped: false }
}

/** Splits a series at missing values so a gap never reads as a straight line. */
function runs(values: readonly (number | undefined)[], xAt: (i: number) => number, yAt: (v: number) => number) {
  const out: Point[][] = []
  let cur: Point[] = []
  values.forEach((value, i) => {
    if (value === undefined || !Number.isFinite(value)) {
      if (cur.length) out.push(cur)
      cur = []
    } else cur.push({ x: xAt(i), y: yAt(value) })
  })
  if (cur.length) out.push(cur)
  return out
}

function Series({ values, height, top, max, gradientId, colorClass, active, crosshair, reference, label }: {
  values: readonly (number | undefined)[]
  height: number
  top: number
  max: number
  gradientId: string
  colorClass: string
  active: number
  crosshair: boolean
  /** Dashed reference value (e.g. the mean), drawn under the data line. */
  reference?: number
  label: string
}) {
  const n = values.length
  const xAt = (i: number) => (n === 1 ? W / 2 : PAD_X + (i * (W - PAD_X * 2)) / (n - 1))
  const yAt = (v: number) => top + (height - top) * (1 - Math.min(v, max) / max)
  const segments = runs(values, xAt, yAt)
  const marked = values[active]
  return (
    <svg viewBox={`0 0 ${W} ${height}`} className={`block w-full overflow-visible ${colorClass}`} aria-hidden>
      <defs>
        <linearGradient id={gradientId} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0%" stopColor="currentColor" stopOpacity={0.18} />
          <stop offset="100%" stopColor="currentColor" stopOpacity={0} />
        </linearGradient>
      </defs>
      <line x1={0} x2={W} y1={height - 0.5} y2={height - 0.5} className="stroke-border" strokeWidth={1} />
      {reference !== undefined && (
        <line x1={0} x2={W} y1={yAt(reference)} y2={yAt(reference)} className="stroke-muted-foreground/70"
          strokeWidth={1.5} strokeDasharray="6 4" />
      )}
      {segments.map((seg, i) => {
        const line = monotonePath(seg)
        if (seg.length === 1) return <circle key={i} cx={seg[0].x} cy={seg[0].y} r={2.5} fill="currentColor" />
        return (
          <g key={i}>
            <path d={`${line} L${seg[seg.length - 1].x},${height} L${seg[0].x},${height} Z`} fill={`url(#${gradientId})`} />
            <path d={line} fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />
          </g>
        )
      })}
      {values.map((v, i) =>
        v !== undefined && v > max ? (
          <path key={`clip-${i}`} d={`M${xAt(i) - 3.5},${top - 1.5} L${xAt(i)},${top - 6} L${xAt(i) + 3.5},${top - 1.5} Z`} fill="currentColor">
            <title>{label}</title>
          </path>
        ) : null
      )}
      {crosshair && (
        <line x1={xAt(active)} x2={xAt(active)} y1={0} y2={height} className="stroke-muted-foreground/40" strokeWidth={1} />
      )}
      {marked !== undefined && (
        <circle cx={xAt(active)} cy={yAt(marked)} r={4} fill="currentColor" className="stroke-popover" strokeWidth={2} />
      )}
    </svg>
  )
}

export function StreamTrend({ samples, mean, peak }: { samples: readonly StreamSample[]; mean?: number; peak: number }) {
  const id = useId()
  const [hover, setHover] = useState<number | null>(null)
  const plotRef = useRef<HTMLDivElement>(null)
  const n = samples.length
  const last = n - 1
  const active = hover ?? last
  const sample = samples[active]
  const rates = samples.map((s) => s.rate)
  const caches = samples.map((s) => s.cachePercent)
  const hasCache = caches.some((v) => v !== undefined)
  const scale = speedScaleMax(rates.filter((r): r is number => r !== undefined && Number.isFinite(r)))

  const pick = (event: PointerEvent<HTMLDivElement>) => {
    const rect = plotRef.current?.getBoundingClientRect()
    if (!rect || rect.width === 0 || n < 2) return
    const x = ((event.clientX - rect.left) / rect.width) * W
    const i = Math.round(((x - PAD_X) / (W - PAD_X * 2)) * (n - 1))
    setHover(Math.max(0, Math.min(last, i)))
  }
  const step = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return
    event.preventDefault()
    setHover((cur) => Math.max(0, Math.min(last, (cur ?? last) + (event.key === "ArrowLeft" ? -1 : 1))))
  }

  return (
    <div className="rounded-lg border border-border/70 px-2.5 pb-2 pt-1.5">
      <div className="flex h-5 items-center justify-between gap-2 text-muted-foreground">
        <span>输出速度</span>
        {hover !== null ? (
          <span className="font-medium text-foreground">{sample.rate === undefined ? "—" : rateLabel(sample.rate)}</span>
        ) : mean !== undefined ? (
          <span className="flex items-center gap-1.5">
            <svg width="14" height="2" aria-hidden className="overflow-visible">
              <line x1="0" x2="14" y1="1" y2="1" className="stroke-muted-foreground" strokeWidth={1.5} strokeDasharray="5 3" />
            </svg>
            均值 {rateLabel(mean)}
          </span>
        ) : null}
      </div>
      <div
        ref={plotRef}
        role="img"
        tabIndex={0}
        aria-label={`近 ${n} 次请求的输出速度${hasCache ? "与缓存命中率" : ""}，可用左右方向键逐个查看`}
        onPointerMove={pick}
        onPointerLeave={() => setHover(null)}
        onKeyDown={step}
        onBlur={() => setHover(null)}
        className="relative mt-1 cursor-crosshair touch-none rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
      >
        <Series values={rates} height={SPEED_H} top={PAD_TOP} max={scale.max} gradientId={`${id}-speed`}
          colorClass={SPEED_COLOR} active={active} crosshair={hover !== null} reference={mean}
          label="超出图表范围，实际值见上方读数" />
        {hasCache && (
          <>
            <div className="mb-1 mt-2 flex h-4 items-center justify-between text-muted-foreground">
              <span>缓存命中</span>
              <span className={hover !== null ? "font-medium text-foreground" : undefined}>
                {sample.cachePercent === undefined ? "—" : `${sample.cachePercent.toFixed(1)}%`}
              </span>
            </div>
            <Series values={caches} height={CACHE_H} top={2} max={100} gradientId={`${id}-cache`}
              colorClass={CACHE_COLOR} active={active} crosshair={hover !== null} label="" />
          </>
        )}
      </div>
      <div className="mt-1.5 flex h-4 items-center justify-between gap-2 text-muted-foreground">
        {hover !== null ? (
          <>
            <span>第 {active + 1}/{n} 次请求</span>
            <span className="truncate">
              {[sample.ttftMs !== undefined && `首响应 ${formatRunDuration(sample.ttftMs)}`,
                sample.outputTokens !== undefined && `${sample.outputTokens.toLocaleString()} Token`].filter(Boolean).join(" · ")}
            </span>
          </>
        ) : (
          <>
            <span>近 {n} 次请求</span>
            <span>峰值 {rateLabel(peak)}</span>
          </>
        )}
      </div>
      <table className="sr-only">
        <caption>近 {n} 次请求明细</caption>
        <thead>
          <tr><th>序号</th><th>输出速度</th><th>缓存命中</th><th>首响应</th><th>输出 Token</th></tr>
        </thead>
        <tbody>
          {samples.map((s, i) => (
            <tr key={i}>
              <td>{i + 1}</td>
              <td>{s.rate === undefined ? "—" : rateLabel(s.rate)}</td>
              <td>{s.cachePercent === undefined ? "—" : `${s.cachePercent.toFixed(1)}%`}</td>
              <td>{s.ttftMs === undefined ? "—" : formatRunDuration(s.ttftMs)}</td>
              <td>{s.outputTokens === undefined ? "—" : s.outputTokens.toLocaleString()}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

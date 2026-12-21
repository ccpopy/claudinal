import { useEffect, useId, useRef, useState, type KeyboardEvent, type PointerEvent } from "react"
import type { StreamSample } from "@/lib/streamMetrics"
import { formatRunDuration } from "@/lib/utils"

export const rateLabel = (rate: number) => `${rate.toFixed(1)} tok/s`

type Point = { x: number; y: number }

const W = 260
const SPEED_H = 60
const CACHE_H = 18
const PAD_X = 5
const PAD_TOP = 7
const CACHE_TOP = 2
const FLOW_MS = 650
const REVEAL_MS = 700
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
    slope.push(dx[i] === 0 ? 0 : (points[i + 1].y - points[i].y) / dx[i])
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

// ---------------------------------------------------------------------------
// Flow animation: every sample keeps its seq, so on update each point glides
// from its old slot to its new one. A new sample slides in from beyond the
// right edge, the oldest slides out to the left, and the scale eases along.
// ---------------------------------------------------------------------------

/** `first` is the seq of the window's first sample; seqs may skip (shared across sessions). */
type Layout = { first: number; n: number }
type PlotPoint = { x: number; rate?: number; cache?: number; rateY?: number; cacheY?: number }
export type Plot = {
  layout: Layout
  speedMax: number
  meanY?: number
  points: ReadonlyMap<number, PlotPoint>
}

const finite = (v: number | undefined): v is number => v !== undefined && Number.isFinite(v)
const lerp = (a: number, b: number, k: number) => a + (b - a) * k
const lerpOpt = (a: number | undefined, b: number | undefined, k: number) =>
  a === undefined ? b : b === undefined ? a : lerp(a, b, k)
const easeInOutCubic = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2)
const easeOutCubic = (t: number) => 1 - (1 - t) ** 3
const slotX = (index: number, n: number) => (n > 1 ? PAD_X + (index * (W - PAD_X * 2)) / (n - 1) : W / 2)
const speedY = (v: number, max: number) =>
  PAD_TOP + (SPEED_H - PAD_TOP) * (1 - (max > 0 ? Math.min(v, max) / max : 0))
const cacheY = (v: number) => CACHE_TOP + (CACHE_H - CACHE_TOP) * (1 - Math.min(Math.max(v, 0), 100) / 100)

export function targetPlot(samples: readonly StreamSample[], mean?: number): Plot {
  const layout = { first: samples[0]?.seq ?? 0, n: samples.length }
  const speedMax = speedScaleMax(samples.map((s) => s.rate).filter(finite)).max
  const points = new Map<number, PlotPoint>()
  samples.forEach((s, i) => {
    points.set(s.seq, {
      x: slotX(i, layout.n),
      rate: s.rate,
      cache: s.cachePercent,
      rateY: finite(s.rate) ? speedY(s.rate, speedMax) : undefined,
      cacheY: finite(s.cachePercent) ? cacheY(s.cachePercent) : undefined
    })
  })
  return { layout, speedMax, meanY: mean !== undefined ? speedY(mean, speedMax) : undefined, points }
}

type YKey = "rateY" | "cacheY"

/**
 * Continue the outermost segment straight past the edge. Placing an entering or leaving
 * point there keeps the monotone tangent at the visible end unchanged, so adding or
 * dropping the off-screen point never makes the curve's edge snap.
 */
function extendEdge(sorted: readonly PlotPoint[], key: YKey, side: "left" | "right", x: number) {
  const [outer, inner] = side === "right" ? [sorted[sorted.length - 1], sorted[sorted.length - 2]] : [sorted[0], sorted[1]]
  const oy = outer?.[key]
  const iy = inner?.[key]
  if (oy === undefined || iy === undefined || outer.x === inner.x) return undefined
  return oy + ((oy - iy) / (outer.x - inner.x)) * (x - outer.x)
}

const bySeq = (plot: Plot) => [...plot.points.entries()].sort(([a], [b]) => a - b).map(([, p]) => p)

/** Position of every point `t` (0..1) of the way from `from` to `to`. */
export function blendPlot(from: Plot | null, to: Plot, t: number): Plot {
  if (!from || t >= 1) return to
  const k = easeInOutCubic(Math.max(0, t))
  const seqs = [...new Set([...from.points.keys(), ...to.points.keys()])].sort((a, b) => a - b)
  const rank = new Map(seqs.map((seq, i) => [seq, i]))
  const fromStart = rank.get(from.layout.first) ?? 0
  const toStart = rank.get(to.layout.first) ?? 0
  const fromSorted = bySeq(from)
  const toSorted = bySeq(to)
  const points = new Map<number, PlotPoint>()
  for (const seq of seqs) {
    const a = from.points.get(seq)
    const b = to.points.get(seq)
    const { rate, cache } = (b ?? a)!
    // Entering points start one slot past the old right edge; leaving ones exit past the left.
    const order = rank.get(seq)!
    const ax = a?.x ?? slotX(order - fromStart, from.layout.n)
    const bx = b?.x ?? slotX(order - toStart, to.layout.n)
    const rateAt = (max: number) => (finite(rate) ? speedY(rate, max) : undefined)
    const cacheAt = finite(cache) ? cacheY(cache) : undefined
    // Entering: start on the extension of the old curve. Leaving: end on the extension of the new one.
    const from_ = (key: YKey, real: number | undefined) =>
      a ? a[key] : real === undefined ? undefined : extendEdge(fromSorted, key, "right", ax) ?? real
    const to_ = (key: YKey, real: number | undefined) =>
      b ? b[key] : real === undefined ? undefined : extendEdge(toSorted, key, "left", bx) ?? real
    points.set(seq, {
      x: lerp(ax, bx, k),
      rate,
      cache,
      rateY: lerpOpt(from_("rateY", rateAt(from.speedMax)), to_("rateY", rateAt(to.speedMax)), k),
      cacheY: lerpOpt(from_("cacheY", cacheAt), to_("cacheY", cacheAt), k)
    })
  }
  return {
    layout: to.layout,
    speedMax: lerp(from.speedMax, to.speedMax, k),
    meanY: lerpOpt(from.meanY, to.meanY, k),
    points
  }
}

function prefersReducedMotion() {
  return typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true
}

/** Runs `onFrame(0..1)` across `ms` on animation frames, restarting whenever `key` changes. */
function useFrames(key: unknown, ms: number, active: boolean, onFrame: (t: number) => void) {
  const frameRef = useRef(onFrame)
  frameRef.current = onFrame
  useEffect(() => {
    if (!active) return
    let raf = 0
    const start = performance.now()
    const tick = (now: number) => {
      // rAF timestamps mark the frame start, which can precede `start` slightly.
      const t = Math.min(1, Math.max(0, (now - start) / ms))
      frameRef.current(t)
      if (t < 1) raf = requestAnimationFrame(tick)
    }
    raf = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(raf)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key])
}

type SeriesItem = { seq: number; x: number; y?: number; over?: boolean }

function Series({ items, height, top, gradientId, clipId, reveal, colorClass, activeSeq, latestSeq, crosshair, referenceY, label }: {
  items: readonly SeriesItem[]
  height: number
  top: number
  gradientId: string
  clipId: string
  reveal: number
  colorClass: string
  activeSeq?: number
  latestSeq?: number
  crosshair: boolean
  /** Dashed reference (e.g. the mean), drawn under the data line. */
  referenceY?: number
  label: string
}) {
  const segments: Point[][] = []
  let cur: Point[] = []
  for (const item of items) {
    if (item.y === undefined) {
      if (cur.length) segments.push(cur)
      cur = []
    } else cur.push({ x: item.x, y: item.y })
  }
  if (cur.length) segments.push(cur)
  const active = items.find((item) => item.seq === activeSeq)
  return (
    <svg viewBox={`0 0 ${W} ${height}`} className={`block w-full overflow-visible ${colorClass}`} aria-hidden>
      <defs>
        <linearGradient id={gradientId} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0%" stopColor="currentColor" stopOpacity={0.18} />
          <stop offset="100%" stopColor="currentColor" stopOpacity={0} />
        </linearGradient>
        <clipPath id={clipId}>
          <rect x={-1} y={-10} width={(W + 4) * reveal} height={height + 14} />
        </clipPath>
      </defs>
      <line x1={0} x2={W} y1={height - 0.5} y2={height - 0.5} className="stroke-border" strokeWidth={1} />
      {referenceY !== undefined && (
        <line x1={0} x2={W} y1={referenceY} y2={referenceY} className="stroke-muted-foreground/70"
          strokeWidth={1.5} strokeDasharray="6 4" />
      )}
      <g clipPath={`url(#${clipId})`}>
        {segments.map((seg, i) => {
          if (seg.length === 1) return <circle key={i} cx={seg[0].x} cy={seg[0].y} r={2.5} fill="currentColor" />
          const line = monotonePath(seg)
          return (
            <g key={i}>
              <path d={`${line} L${seg[seg.length - 1].x},${height} L${seg[0].x},${height} Z`} fill={`url(#${gradientId})`} />
              <path d={line} fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />
            </g>
          )
        })}
        {items.map((item) =>
          item.over ? (
            <path key={`clip-${item.seq}`} fill="currentColor"
              d={`M${item.x - 3.5},${top - 1.5} L${item.x},${top - 6} L${item.x + 3.5},${top - 1.5} Z`}>
              <title>{label}</title>
            </path>
          ) : null
        )}
        {crosshair && active && (
          <line x1={active.x} x2={active.x} y1={0} y2={height} className="stroke-muted-foreground/40" strokeWidth={1} />
        )}
        {active?.y !== undefined && (
          <>
            {active.seq === latestSeq && !crosshair && (
              <circle key={`halo-${active.seq}`} cx={active.x} cy={active.y} r={4} fill="currentColor" className="trend-halo" />
            )}
            <circle cx={active.x} cy={active.y} r={4} fill="currentColor" className="stroke-popover" strokeWidth={2} />
          </>
        )}
      </g>
    </svg>
  )
}

type Flow = { key: string; from: Plot | null; target: Plot; t: number; reveal: number; revealKey: number }

export function StreamTrend({ samples, mean, peak }: { samples: readonly StreamSample[]; mean?: number; peak: number }) {
  const id = useId()
  const [hover, setHover] = useState<number | null>(null)
  const plotRef = useRef<HTMLDivElement>(null)
  const n = samples.length
  const last = n - 1
  const active = hover ?? last
  const sample = samples[active]
  const hasCache = samples.some((s) => s.cachePercent !== undefined)
  const target = targetPlot(samples, mean)
  const key = `${samples[0]?.seq}:${samples[last]?.seq}:${n}`

  const [reduced] = useState(prefersReducedMotion)
  const [flow, setFlow] = useState<Flow>(() => ({ key, from: null, target, t: 1, reveal: reduced ? 1 : 0, revealKey: 0 }))
  if (flow.key !== key) {
    // Continue from where the line is drawn right now, so a quick follow-up never jumps.
    // No shared sample means another session: draw it in afresh instead of morphing.
    const shown = blendPlot(flow.from, flow.target, flow.t)
    const continues = !reduced && samples.some((s) => shown.points.has(s.seq))
    setFlow(continues
      ? { ...flow, key, from: shown, target, t: 0 }
      : { key, from: null, target, t: 1, reveal: reduced ? 1 : 0, revealKey: flow.revealKey + 1 })
  }

  useFrames(flow.key, FLOW_MS, flow.t < 1, (t) => setFlow((s) => (s.key === flow.key ? { ...s, t } : s)))
  useFrames(flow.revealKey, REVEAL_MS, flow.reveal < 1,
    (t) => setFlow((s) => ({ ...s, reveal: easeOutCubic(t) })))

  const plot = blendPlot(flow.from, target, flow.t)
  const items = [...plot.points.entries()].sort(([a], [b]) => a - b)
  const speedItems = items.map(([seq, p]) => ({
    seq, x: p.x, y: p.rateY, over: finite(p.rate) && p.rate > plot.speedMax
  }))
  const cacheItems = items.map(([seq, p]) => ({ seq, x: p.x, y: p.cacheY }))
  const activeSeq = sample?.seq
  const latestSeq = samples[last]?.seq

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
        <Series items={speedItems} height={SPEED_H} top={PAD_TOP} gradientId={`${id}-speed`} clipId={`${id}-speed-clip`}
          reveal={flow.reveal} colorClass={SPEED_COLOR} activeSeq={activeSeq} latestSeq={latestSeq}
          crosshair={hover !== null} referenceY={plot.meanY} label="超出图表范围，实际值见上方读数" />
        {hasCache && (
          <>
            <div className="mb-1 mt-2 flex h-4 items-center justify-between text-muted-foreground">
              <span>缓存命中</span>
              <span className={hover !== null ? "font-medium text-foreground" : undefined}>
                {sample.cachePercent === undefined ? "—" : `${sample.cachePercent.toFixed(1)}%`}
              </span>
            </div>
            <Series items={cacheItems} height={CACHE_H} top={CACHE_TOP} gradientId={`${id}-cache`} clipId={`${id}-cache-clip`}
              reveal={flow.reveal} colorClass={CACHE_COLOR} activeSeq={activeSeq} crosshair={hover !== null} label="" />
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
            <tr key={s.seq}>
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

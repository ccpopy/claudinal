import { loadThirdPartyApiConfig } from "@/lib/thirdPartyApi"
import type { OauthUsage, OauthUsageWindow } from "@/lib/ipc"

/** 当前是否走 Anthropic 官方端点（非第三方 API） */
export function isOfficialApi(): boolean {
  const cfg = loadThirdPartyApiConfig()
  return !cfg.enabled
}

/** 重置倒计时（两段精度）："1d4h" / "2h30m" / "42m" / "等待更新" */
export function shortResets(resetsAt: string | null | undefined, now = Date.now()): string {
  if (!resetsAt) return ""
  const ms = Date.parse(resetsAt) - now
  if (!Number.isFinite(ms)) return ""
  if (ms <= 0) return "等待更新"
  if (ms < 60_000) return "不到1m"
  const totalMin = Math.floor(ms / 60_000)
  const days = Math.floor(totalMin / 1440)
  const hours = Math.floor((totalMin % 1440) / 60)
  const mins = totalMin % 60
  if (days > 0) return hours > 0 ? `${days}d${hours}h` : `${days}d`
  if (hours > 0) return mins > 0 ? `${hours}h${mins}m` : `${hours}h`
  return `${mins}m`
}

const clampPercent = (value: number) => Math.max(0, Math.min(100, Math.round(value)))
const windowPercent = (window: OauthUsageWindow | null | undefined) =>
  window && Number.isFinite(window.utilization) ? clampPercent(window.utilization) : null

export function fiveHourPercent(usage: OauthUsage | null | undefined): number | null {
  return windowPercent(usage?.five_hour)
}

export const CLAUDE_USAGE_URL = "https://claude.ai/new#settings/usage"

export function resetTime(resetsAt: string | null | undefined): string {
  if (!resetsAt || !Number.isFinite(Date.parse(resetsAt))) return ""
  return new Date(resetsAt).toLocaleString("zh-CN", {
    month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit"
  })
}

export function resetCountdown(resetsAt: string | null | undefined, now = Date.now()): string {
  if (!resetsAt || !Number.isFinite(Date.parse(resetsAt))) return "重置时间暂未提供"
  const ms = Date.parse(resetsAt) - now
  if (ms <= 0) return "已到重置时间，等待更新"
  const minutes = Math.ceil(ms / 60_000)
  if (minutes < 60) return `${minutes} 分钟后重置`
  const hours = Math.floor(minutes / 60)
  if (hours >= 24) return `${Math.floor(hours / 24)} 天 ${hours % 24} 小时后重置`
  return `${hours} 小时 ${minutes % 60} 分钟后重置`
}

export interface LimitResetGrant {
  id: string
  remaining: number
  endsAt: string | null
  startsAt: string | null
  limits: string[]
  usable: boolean
  paused: boolean
  /** The reset also takes this week's scoped-model usage off the weekly limit. */
  givesBackWeekly: boolean
  /** Model of the scoped weekly limit this grant clears, when unambiguous. */
  scopedModel: string | null
  /** Server-provided description (English). */
  label: string | null
}

export interface ScopedWeeklyLimit {
  name: string
  utilization: number
  resetsAt: string | null
  /** Share of the overall weekly limit this model may use. */
  allowancePercent?: number
}

export type LimitResets = { kind: "unknown" } | { kind: "known"; remaining: number; grants: LimitResetGrant[] }

const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)
const optionalDate = (value: unknown) => value == null
  || typeof value === "string" && Number.isFinite(Date.parse(value))

/** Valid `weekly_scoped` rows with their `limits` index. */
function scopedRows(data: OauthUsage | null | undefined): { index: number; limit: ScopedWeeklyLimit }[] {
  const limits: unknown = data?.limits
  if (!Array.isArray(limits)) return []
  const shares: unknown = data?.weekly_scoped_shares
  const rows = limits.flatMap((limit: unknown, index) => {
    if (!record(limit) || limit.kind !== "weekly_scoped"
      || typeof limit.percent !== "number" || !Number.isFinite(limit.percent)) return []
    const scope = limit.scope
    const model = record(scope) ? scope.model : null
    const name = record(model) ? model.display_name : null
    if (typeof name !== "string" || !name) return []
    const share: unknown = Array.isArray(shares)
      ? shares.find((item: unknown) => record(item) && item.limit_index === index) : undefined
    const allowance = record(share) ? share.allowance_percent_of_weekly : undefined
    return [{ index, limit: {
      name, utilization: limit.percent,
      resetsAt: typeof limit.resets_at === "string" ? limit.resets_at : null,
      allowancePercent: typeof allowance === "number" && Number.isFinite(allowance) ? allowance : undefined,
    } }]
  })
  // CLI events carry a single per-model bucket; it identifies a row only when there is one.
  const live: unknown = rows.length === 1 ? data?.seven_day_overage_included : null
  if (record(live) && typeof live.utilization === "number" && Number.isFinite(live.utilization)) {
    rows[0].limit = { ...rows[0].limit, utilization: live.utilization,
      resetsAt: typeof live.resets_at === "string" ? live.resets_at : null }
  }
  return rows
}

/** Model-scoped weekly limits from `limits` with live CLI values; malformed entries are skipped. */
export function scopedWeeklyLimits(data: OauthUsage | null | undefined): ScopedWeeklyLimit[] {
  return scopedRows(data).map(row => row.limit)
}

/** Scoped weekly limits not already shown by a legacy `seven_day_sonnet/opus` window. */
export function extraScopedWeeklyLimits(data: OauthUsage | null | undefined): ScopedWeeklyLimit[] {
  return scopedWeeklyLimits(data).filter(({ name }) => !(["sonnet", "opus"] as const)
    .some(model => name.toLowerCase().includes(model) && data?.[`seven_day_${model}`]))
}

/** Composer ring and popover labels. */
export const planLabels = {
  session: "5 小时",
  weeklyAll: "每周全部模型",
  weeklyScoped: (name: string) => `每周 ${name}`,
}

/**
 * The `limits` row the server marks `is_active` for a single-value indicator,
 * with the live CLI window where one exists; the five-hour window without one.
 */
export function activePlanRow(usage: OauthUsage | null | undefined): { label: string | null; percent: number } | null {
  const limits: unknown = usage?.limits
  const rows: unknown[] = Array.isArray(limits) ? limits : []
  const index = rows.findIndex(limit => record(limit) && limit.is_active === true)
  const row = rows[index]
  if (record(row) && typeof row.percent === "number" && Number.isFinite(row.percent)) {
    const own = clampPercent(row.percent)
    if (row.kind === "session") return { label: planLabels.session, percent: windowPercent(usage?.five_hour) ?? own }
    if (row.kind === "weekly_all") return { label: planLabels.weeklyAll, percent: windowPercent(usage?.seven_day) ?? own }
    if (row.kind !== "weekly_scoped") return { label: null, percent: own }
    const scoped = scopedRows(usage).find(item => item.index === index)?.limit
    if (scoped) return { label: planLabels.weeklyScoped(scoped.name), percent: clampPercent(scoped.utilization) }
  }
  const percent = fiveHourPercent(usage)
  return percent === null ? null : { label: planLabels.session, percent }
}

/** CLI's cedar_ember status is authoritative. Missing/unsupported is not zero. */
export function limitResets(data: OauthUsage | null, now = Date.now()): LimitResets {
  const status = data?.cedar_ember
  if (!record(status) || status.eligible !== true || !Array.isArray(status.grants)) return { kind: "unknown" }
  const grants: LimitResetGrant[] = []
  const cooldown = status.cooldown_until
  const cooldownClear = optionalDate(cooldown) && (cooldown == null || Date.parse(String(cooldown)) <= now)
  const ids = new Set<string>()
  const scoped = scopedWeeklyLimits(data)
  const scopedModel = scoped.length === 1 ? scoped[0].name : null
  const labels: Record<string, string> = {
    five_hour: "5 小时会话额度", seven_day: "每周额度",
    seven_day_opus: "Opus 每周额度", seven_day_sonnet: "Sonnet 每周额度",
    // The model-scoped weekly limit (`limits[].kind === "weekly_scoped"`).
    seven_day_overage_included: scopedModel ? `${scopedModel} 每周额度` : "模型专属每周额度",
  }
  for (const value of status.grants) {
    if (!record(value) || typeof value.id !== "string" || !value.id || ids.has(value.id)
      || typeof value.resets_left !== "number" || !Number.isSafeInteger(value.resets_left) || value.resets_left < 0
      || value.resets_total != null && (typeof value.resets_total !== "number"
        || !Number.isSafeInteger(value.resets_total) || value.resets_total < value.resets_left)
      || typeof value.paused !== "boolean"
      || !optionalDate(value.ends_at) || !optionalDate(value.starts_at)) return { kind: "unknown" }
    ids.add(value.id)
    const endsAt = typeof value.ends_at === "string" ? value.ends_at : null
    const startsAt = typeof value.starts_at === "string" ? value.starts_at : null
    if (value.paused || endsAt && Date.parse(endsAt) <= now || startsAt && Date.parse(startsAt) > now) continue
    const clears: unknown[] = Array.isArray(value.clears) ? value.clears : []
    grants.push({
      id: value.id, remaining: value.resets_left, endsAt,
      startsAt,
      // Unknown keys stay visible as-is: hiding them understates what a reset does.
      limits: clears.flatMap(key =>
        typeof key === "string" && key ? [Object.hasOwn(labels, key) ? labels[key] : key] : []),
      usable: value.usable_now === true && cooldownClear
        && (value.use_requires_limit === false || status.at_limit === true), paused: value.paused,
      givesBackWeekly: value.gives_back_weekly === true,
      scopedModel: clears.includes("seven_day_overage_included") ? scopedModel : null,
      label: typeof value.label === "string" && value.label ? value.label : null,
    })
  }
  const remaining = grants.reduce((total, grant) => total + grant.remaining, 0)
  return Number.isSafeInteger(remaining) ? { kind: "known", remaining, grants } : { kind: "unknown" }
}

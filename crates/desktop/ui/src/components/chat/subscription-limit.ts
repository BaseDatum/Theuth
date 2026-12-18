import type {
  LimitStatus,
  LoginInfo,
  ModelInfo,
  ProviderInfo,
  ProviderLimits,
  UsageLimits,
  UsageWindow,
} from '@/rpc/bindings/method.agent.output'
import { ago, when } from '@/lib/costs/format'
import { subscriptionProviders } from '@/lib/onboarding/subscription-value'

export type LimitTone = 'ok' | 'warn' | 'limited'
export type LimitDisplayMode = 'used' | 'remaining'
export type PaceTone = 'muted' | 'amber' | 'red'

export type LimitPace = {
  /** Clamped used fraction, 0..1. */
  used: number
  /** Clamped elapsed fraction of the reset window, 0..1. */
  elapsed: number
  /** Colour tone derived from usage vs elapsed pace. */
  tone: PaceTone
  /** Compact percentage label shown beside the bar, e.g. `60%`. */
  pctText: string
}

export type LimitGlance = {
  text: string
  tone: LimitTone
  title: string
  ariaLabel: string
  windowId: string
  rowId: string
  /** Present when the binding window has a known duration and future reset time; renders the pace bar. */
  pace: LimitPace | null
}

export type AgyBucket = 'gemini' | 'claude_gpt'

/** True when `agent` names an Antigravity (`agy`) harness, local or on a mesh node (`agy@P50`). */
export function isAgyHarness(agent: string | null | undefined): boolean {
  if (!agent) return false
  const base = agent.trim().split('@')[0]?.trim().toLowerCase() ?? ''
  return (
    base === 'agy' ||
    base === 'antigravity' ||
    base.startsWith('agy-') ||
    base.startsWith('agy_') ||
    base.startsWith('antigravity-') ||
    base.startsWith('antigravity_')
  )
}

/** Which `agy` quota pool `modelId` draws from: Gemini models vs Claude & GPT models. */
export function agyBucketOfModel(modelId: string | null | undefined): AgyBucket | null {
  if (!modelId) return null
  const slug = (modelId.includes('/') ? modelId.slice(modelId.indexOf('/') + 1) : modelId).trim().toLowerCase()
  if (!slug) return null
  if (slug.includes('gemini') || slug.includes('orchestrator')) return 'gemini'
  if (
    slug.includes('claude') ||
    slug.includes('opus') ||
    slug.includes('sonnet') ||
    slug.includes('haiku') ||
    slug.includes('gpt') ||
    /(^|[-_/])o[134]($|[-_/])/.test(slug)
  ) {
    return 'claude_gpt'
  }
  return null
}

/** Which `agy` quota pool a `UsageWindow` belongs to (`gemini:*` vs `claude_gpt:*`). */
export function agyBucketOfWindow(w: Pick<UsageWindow, 'id' | 'label'>): AgyBucket | null {
  if (w.id.startsWith('gemini:')) return 'gemini'
  if (w.id.startsWith('claude_gpt:')) return 'claude_gpt'
  const lower = w.label.toLowerCase()
  if (lower.includes('gemini')) return 'gemini'
  if (lower.includes('claude') || lower.includes('gpt')) return 'claude_gpt'
  return null
}

const CLAUDE_FAMILIES = ['opus', 'sonnet', 'haiku'] as const
type ClaudeFamily = (typeof CLAUDE_FAMILIES)[number]

function claudeFamilyOf(text: string): ClaudeFamily | null {
  const lower = text.toLowerCase()
  for (const fam of CLAUDE_FAMILIES) {
    if (new RegExp(`(^|[^a-z])${fam}([^a-z]|$)`).test(lower)) return fam
  }
  return null
}

const normSlug = (s: string): string =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '')

/** True when `w` applies to `modelId` (drops windows scoped to a different model family or `agy` bucket). */
function windowMatchesModel(w: UsageWindow, modelId: string | null | undefined): boolean {
  if (!modelId) return true
  const winAgy = agyBucketOfWindow(w)
  if (winAgy !== null) {
    const modelAgy = agyBucketOfModel(modelId)
    if (modelAgy !== null && winAgy !== modelAgy) return false
    return true
  }
  const winClaude = claudeFamilyOf(w.id) ?? claudeFamilyOf(w.label)
  if (winClaude !== null) {
    const sessionClaude = claudeFamilyOf(modelId)
    if (sessionClaude !== null && winClaude !== sessionClaude) return false
  }
  // Codex extra metered features (`<feature>:primary` / `<feature>:secondary`) carry the feature/model name before ` · `.
  if (/:(primary|secondary)$/.test(w.id)) {
    const prefix = w.label.split(' · ')[0]?.trim()
    if (prefix) {
      const slug = modelId.includes('/') ? modelId.slice(modelId.indexOf('/') + 1) : modelId
      const normFeature = normSlug(prefix)
      const normModel = normSlug(slug)
      if (normFeature && normModel && !normModel.includes(normFeature)) return false
    }
  }
  return true
}

/** Effective window reading at `now`: a passed reset reads as unused (0). */
export function effectiveWindow(w: UsageWindow, now: number): UsageWindow {
  if (w.resets_at_ms != null && w.resets_at_ms <= now) {
    return { ...w, used_fraction: 0 }
  }
  return w
}

/**
 * Pick the single most relevant subscription window for `modelId` at `now`:
 * 1. drop windows scoped to a different model family (e.g. `seven_day_sonnet` on an Opus session);
 * 2. prefer the provider-nominated `representative_claim` match;
 * 3. else an exhausted window (`used_fraction >= 1.0`) with the latest reset;
 * 4. else the highest `used_fraction`, tie-breaking on the shorter window.
 */
export function pickRelevantWindow(
  row: Pick<ProviderLimits, 'windows' | 'representative_claim'>,
  modelId: string | null | undefined,
  now: number,
): UsageWindow | null {
  const candidates = row.windows
    .filter((w) => windowMatchesModel(w, modelId))
    .map((w) => effectiveWindow(w, now))
  if (candidates.length === 0) return null

  const claim = row.representative_claim?.trim()
  if (claim) {
    const claimed = candidates.find((w) => w.id === claim)
    if (claimed) return claimed
  }

  const exhausted = candidates.filter((w) => w.used_fraction >= 1)
  if (exhausted.length > 0) {
    return exhausted.reduce((best, w) => {
      const a = best.resets_at_ms ?? -1
      const b = w.resets_at_ms ?? -1
      if (b !== a) return b > a ? w : best
      if (w.used_fraction !== best.used_fraction) return w.used_fraction > best.used_fraction ? w : best
      return (w.window_secs ?? Infinity) < (best.window_secs ?? Infinity) ? w : best
    })
  }

  return candidates.reduce((best, w) => {
    if (w.used_fraction !== best.used_fraction) return w.used_fraction > best.used_fraction ? w : best
    return (w.window_secs ?? Infinity) < (best.window_secs ?? Infinity) ? w : best
  })
}

/** Resolve window duration in seconds from wire `window_secs`, else derive from kind/label. Returns `null` when unknown. */
export function resolveWindowSecs(w: Pick<UsageWindow, 'window_secs' | 'id' | 'label'>): number | null {
  if (w.window_secs != null && Number.isFinite(w.window_secs) && w.window_secs > 0) {
    return w.window_secs
  }
  const tag = `${w.id} ${w.label}`.toLowerCase()
  const dayMatch = tag.match(/(?:^|[^a-z0-9])(\d+)\s*-?\s*(?:days?|d)(?=$|[^a-z0-9])/)
  if (dayMatch) {
    const n = Number(dayMatch[1])
    if (n > 0) return n * 86_400
  }
  const hourMatch = tag.match(/(?:^|[^a-z0-9])(\d+)\s*-?\s*(?:hours?|hrs?|h)(?=$|[^a-z0-9])/)
  if (hourMatch) {
    const n = Number(hourMatch[1])
    if (n > 0) return n * 3_600
  }
  const minMatch = tag.match(/(?:^|[^a-z0-9])(\d+)\s*-?\s*(?:minutes?|mins?|m)(?=$|[^a-z0-9])/)
  if (minMatch) {
    const n = Number(minMatch[1])
    if (n > 0) return n * 60
  }
  if (tag.includes('five_hour') || tag.includes('five-hour') || tag.includes('five hour')) return 18_000
  if (
    tag.includes('seven_day') ||
    tag.includes('seven-day') ||
    tag.includes('seven day') ||
    /(?:^|[^a-z0-9])week(?:ly)?(?=$|[^a-z0-9])/.test(tag)
  ) {
    return 604_800
  }
  if (/(?:^|[^a-z0-9])daily(?=$|[^a-z0-9])/.test(tag)) return 86_400
  if (
    tag.includes('thirty_day') ||
    tag.includes('thirty-day') ||
    /(?:^|[^a-z0-9])month(?:ly)?(?=$|[^a-z0-9])/.test(tag)
  ) {
    return 30 * 86_400
  }
  return null
}

/**
 * Elapsed fraction of `w` at `now`: `1 - (resets_at_ms - now) / window_length`, clamped to `[0, 1]`.
 * Returns `null` when the window length cannot be determined, `resets_at_ms` is absent, or the reset is in the past.
 */
export function windowElapsedFraction(
  w: Pick<UsageWindow, 'window_secs' | 'resets_at_ms' | 'id' | 'label'>,
  now: number,
): number | null {
  const windowSecs = resolveWindowSecs(w)
  if (windowSecs == null || windowSecs <= 0) return null
  if (w.resets_at_ms == null || !Number.isFinite(w.resets_at_ms) || w.resets_at_ms <= now) return null
  const raw = 1 - (w.resets_at_ms - now) / (windowSecs * 1000)
  return Math.min(1, Math.max(0, raw))
}

const PACE_EPS = 1e-9

/**
 * Pace colour for usage vs elapsed fraction:
 * - `muted` when usage is at or behind pace (`used <= elapsed`);
 * - `amber` when ahead of pace (`elapsed < used <= elapsed + 0.15`);
 * - `red` when well ahead (`used > elapsed + 0.15`), exhausted (`used >= 1`), or status is `limited`.
 */
export function paceTone(usedFraction: number, elapsedFraction: number, status?: LimitStatus): PaceTone {
  if (usedFraction >= 1 || status === 'limited') return 'red'
  if (usedFraction > elapsedFraction + 0.15 + PACE_EPS) return 'red'
  if (usedFraction > elapsedFraction + PACE_EPS) return 'amber'
  return 'muted'
}

/** Human-friendly elapsed position inside a window: `day 4 of 7`, `3h 10m of 5h`, `20m of 45m`. */
export function formatPaceElapsed(elapsedFraction: number, windowSecs: number): string {
  const clamped = Math.min(1, Math.max(0, elapsedFraction))
  if (windowSecs >= 2 * 86_400) {
    const totalDays = Math.round(windowSecs / 86_400)
    const day = Math.min(totalDays, Math.max(1, Math.floor(clamped * totalDays) + 1))
    return `day ${day} of ${totalDays}`
  }
  if (windowSecs >= 3_600) {
    const totalMins = Math.round(windowSecs / 60)
    const elapsedMins = Math.min(totalMins, Math.max(0, Math.round(clamped * totalMins)))
    const eh = Math.floor(elapsedMins / 60)
    const em = elapsedMins % 60
    const elapsedStr = eh > 0 ? (em > 0 ? `${eh}h ${em}m` : `${eh}h`) : `${em}m`
    const th = Math.floor(totalMins / 60)
    const tm = totalMins % 60
    const totalStr = tm > 0 ? `${th}h ${tm}m` : `${th}h`
    return `${elapsedStr} of ${totalStr}`
  }
  const totalMins = Math.max(1, Math.round(windowSecs / 60))
  const elapsedMins = Math.min(totalMins, Math.max(0, Math.round(clamped * totalMins)))
  return `${elapsedMins}m of ${totalMins}m`
}

/** Single-window tooltip line: e.g. `Weekly limit · 60% used · day 4 of 7 · resets Mon 09:00`. */
export function formatPaceTooltip(
  w: UsageWindow,
  now: number,
  mode: LimitDisplayMode = 'used',
): string {
  const eff = effectiveWindow(w, now)
  const rawLabel = eff.label.trim() || windowShortLabel(eff)
  const name = /\blimit$/i.test(rawLabel) ? rawLabel : `${rawLabel} limit`
  const pct = Math.round(Math.max(0, eff.used_fraction) * 100)
  const parts = [name, `${pct}% used`]
  const windowSecs = resolveWindowSecs(eff)
  const elapsed = windowElapsedFraction(eff, now)
  if (elapsed !== null && windowSecs !== null) {
    parts.push(formatPaceElapsed(elapsed, windowSecs))
  }
  if (eff.resets_at_ms != null && eff.resets_at_ms > now) {
    parts.push(`resets ${when(eff.resets_at_ms, now)}`)
  } else if (mode === 'remaining' && eff.used_fraction === 0) {
    parts.push('unused')
  }
  return parts.join(' · ')
}

/** Compute pace bar reading for `w` at `now`, or `null` when the period or future reset is unknown. */
export function resolveWindowPace(
  w: UsageWindow,
  now: number,
  status?: LimitStatus,
): LimitPace | null {
  const eff = effectiveWindow(w, now)
  const elapsed = windowElapsedFraction(eff, now)
  if (elapsed === null) return null
  const used = Math.min(1, Math.max(0, eff.used_fraction))
  const pct = Math.round(Math.max(0, eff.used_fraction) * 100)
  return {
    used,
    elapsed,
    tone: paceTone(eff.used_fraction, elapsed, status),
    pctText: `${pct}%`,
  }
}

/** Compact span label derived from `window_secs` (`5h`, `7d`, `30d`), with fallback for null `window_secs`. */
export function windowShortLabel(w: Pick<UsageWindow, 'window_secs' | 'id' | 'label'>): string {
  const secs = w.window_secs
  if (secs != null && secs > 0) {
    if (secs % 86_400 === 0) return `${secs / 86_400}d`
    if (secs >= 86_400) return `${Math.round(secs / 86_400)}d`
    if (secs % 3_600 === 0) return `${secs / 3_600}h`
    if (secs >= 3_600) return `${Math.round(secs / 3_600)}h`
    return `${Math.max(1, Math.ceil(secs / 60))}m`
  }
  const tag = `${w.id} ${w.label}`.toLowerCase()
  if (tag.includes('month')) return '30d'
  if (tag.includes('week') || tag.includes('7d') || tag.includes('seven_day')) return '7d'
  if (tag.includes('5h') || tag.includes('5-hour') || tag.includes('five_hour')) return '5h'
  if (tag.includes('day') || tag.includes('daily') || tag.includes('1d')) return '1d'
  return w.label
}

/** Visual tone for the glance: limited at ≥100% or status limited, warn at ≥80% or status warn, else ok. */
export function limitTone(w: Pick<UsageWindow, 'used_fraction'>, status?: LimitStatus): LimitTone {
  if (w.used_fraction >= 1 || status === 'limited') return 'limited'
  if (w.used_fraction >= 0.8 || status === 'warn') return 'warn'
  return 'ok'
}

/**
 * Format one window for the composer strip: e.g. `5h 42% · 14:20`, `7d 77% left · Mon 10:34` (in `remaining` mode),
 * or `5h limited · 14:20` when exhausted/limited. The span comes from `window_secs` and the reset time uses `when()`.
 */
export function formatLimitGlance(
  w: UsageWindow,
  now: number,
  status?: LimitStatus,
  mode: LimitDisplayMode = 'used',
): string {
  const eff = effectiveWindow(w, now)
  const label = windowShortLabel(eff)
  const limited = limitTone(eff, status) === 'limited'
  const head = limited
    ? `${label} limited`
    : mode === 'remaining'
      ? `${label} ${Math.round(Math.min(100, Math.max(0, (1 - eff.used_fraction) * 100)))}% left`
      : `${label} ${Math.round(Math.max(0, eff.used_fraction) * 100)}%`
  const reset = eff.resets_at_ms != null && eff.resets_at_ms > now ? when(eff.resets_at_ms, now) : null
  return reset ? `${head} · ${reset}` : head
}

/** Tooltip listing every window of `row` with pace info and reset time, plus cached age (in `remaining` mode) and estimated cost. */
export function formatLimitTitle(
  row: Pick<ProviderLimits, 'windows'> & { observed_at_ms?: number | null },
  now: number,
  cost?: { exact: string } | null,
  mode: LimitDisplayMode = 'used',
  primaryWindowId?: string,
): string {
  const ordered = primaryWindowId
    ? [
        ...row.windows.filter((w) => w.id === primaryWindowId),
        ...row.windows.filter((w) => w.id !== primaryWindowId),
      ]
    : row.windows
  const lines = ordered.map((raw) => formatPaceTooltip(raw, now, mode))
  if (mode === 'remaining' && row.observed_at_ms != null) {
    lines.push(`Updated ${ago(row.observed_at_ms, now)}`)
  }
  if (cost) lines.push(`Estimated cost: ${cost.exact}`)
  return lines.join('\n')
}

/** Resolve the provider id for `modelId` from the catalog, falling back to its `provider/` prefix. */
export function resolveModelProvider(modelId: string | null | undefined, models: readonly ModelInfo[]): string | null {
  if (!modelId) return null
  const found = models.find((m) => m.id === modelId)
  if (found?.provider) return found.provider
  const slash = modelId.indexOf('/')
  return slash > 0 ? modelId.slice(0, slash) : null
}

/**
 * Resolve the `LimitsHub` row id for a subscription-routed provider:
 * - `opencode-go` → `opencode-go:api_key`
 * - any logged-in provider with no API key (including OAuth account instances) → `${provider}:oauth`
 */
export function subscriptionLimitRowId(
  provider: string | null | undefined,
  logins: readonly LoginInfo[] | undefined,
  providers: readonly ProviderInfo[] | undefined,
): string | null {
  if (!provider) return null
  if (provider === 'opencode-go') return 'opencode-go:api_key'
  if (!logins) return null
  return subscriptionProviders(logins, providers).some((l) => l.name === provider) ? `${provider}:oauth` : null
}

/** Resolve the composer's subscription limit glance, or `null` to fall back to the session price. */
export function resolveSubscriptionLimit(args: {
  agent?: string | null
  modelId: string | null | undefined
  models: readonly ModelInfo[]
  logins: readonly LoginInfo[] | undefined
  providers: readonly ProviderInfo[] | undefined
  limits: UsageLimits | undefined
  now: number
  cost?: { exact: string } | null
}): LimitGlance | null {
  if (!args.limits) return null
  if (isAgyHarness(args.agent)) {
    const row = args.limits.providers.find((r) => r.id === 'agy:cli' || r.provider === 'agy')
    if (!row) return null
    const win = pickRelevantWindow(row, args.modelId, args.now)
    if (!win) return null
    // Independent quota pools (Gemini vs Claude & GPT): derive tone from the matching bucket's window alone.
    const tone = limitTone(win)
    const text = formatLimitGlance(win, args.now, undefined, 'remaining')
    const pace = resolveWindowPace(win, args.now)
    const title = formatLimitTitle(row, args.now, args.cost, 'remaining', win.id)
    const bucket = agyBucketOfWindow(win)
    const bucketLabel = bucket === 'gemini' ? 'Gemini' : bucket === 'claude_gpt' ? 'Claude & GPT' : null
    return {
      text,
      tone,
      title,
      ariaLabel: pace
        ? `${row.label} · ${formatPaceTooltip(win, args.now, 'remaining')}`
        : bucketLabel
          ? `${row.label} · ${bucketLabel} usage limit ${text}`
          : `${row.label} usage limit ${text}`,
      windowId: win.id,
      rowId: row.id,
      pace,
    }
  }
  const provider = resolveModelProvider(args.modelId, args.models)
  const rowId = subscriptionLimitRowId(provider, args.logins, args.providers)
  if (!rowId) return null
  const row = args.limits.providers.find((r) => r.id === rowId)
  if (!row) return null
  const win = pickRelevantWindow(row, args.modelId, args.now)
  if (!win) return null
  const tone = limitTone(win, row.status)
  const text = formatLimitGlance(win, args.now, row.status)
  const pace = resolveWindowPace(win, args.now, row.status)
  const title = formatLimitTitle(row, args.now, args.cost, 'used', win.id)
  return {
    text,
    tone,
    title,
    ariaLabel: pace ? `${row.label} · ${formatPaceTooltip(win, args.now)}` : `${row.label} usage limit ${text}`,
    windowId: win.id,
    rowId: row.id,
    pace,
  }
}

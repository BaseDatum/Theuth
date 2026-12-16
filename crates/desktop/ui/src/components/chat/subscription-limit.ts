import type {
  LimitStatus,
  LoginInfo,
  ModelInfo,
  ProviderInfo,
  ProviderLimits,
  UsageLimits,
  UsageWindow,
} from '@/rpc/bindings/method.agent.output'
import { when } from '@/lib/costs/format'
import { subscriptionProviders } from '@/lib/onboarding/subscription-value'

export type LimitTone = 'ok' | 'warn' | 'limited'

export type LimitGlance = {
  text: string
  tone: LimitTone
  title: string
  ariaLabel: string
  windowId: string
  rowId: string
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

/** True when `w` applies to `modelId` (drops windows scoped to a different model family). */
function windowMatchesModel(w: UsageWindow, modelId: string | null | undefined): boolean {
  if (!modelId) return true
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
 * Format one window for the composer strip: e.g. `5h 42% · 14:20`, or `5h limited · 14:20` when exhausted/limited.
 * The span comes from `window_secs` and the reset time uses `when()`.
 */
export function formatLimitGlance(w: UsageWindow, now: number, status?: LimitStatus): string {
  const eff = effectiveWindow(w, now)
  const label = windowShortLabel(eff)
  const limited = limitTone(eff, status) === 'limited'
  const head = limited ? `${label} limited` : `${label} ${Math.round(Math.max(0, eff.used_fraction) * 100)}%`
  const reset = eff.resets_at_ms != null && eff.resets_at_ms > now ? when(eff.resets_at_ms, now) : null
  return reset ? `${head} · ${reset}` : head
}

/** Tooltip listing every window of `row` with % and reset time, plus the session's estimated cost when present. */
export function formatLimitTitle(
  row: Pick<ProviderLimits, 'windows'>,
  now: number,
  cost?: { exact: string } | null,
): string {
  const lines = row.windows.map((raw) => {
    const w = effectiveWindow(raw, now)
    const pct = Math.round(Math.max(0, w.used_fraction) * 100)
    const reset = w.resets_at_ms != null && w.resets_at_ms > now ? ` · resets ${when(w.resets_at_ms, now)}` : ''
    return `${w.label}: ${pct}%${reset}`
  })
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
  modelId: string | null | undefined
  models: readonly ModelInfo[]
  logins: readonly LoginInfo[] | undefined
  providers: readonly ProviderInfo[] | undefined
  limits: UsageLimits | undefined
  now: number
  cost?: { exact: string } | null
}): LimitGlance | null {
  const provider = resolveModelProvider(args.modelId, args.models)
  const rowId = subscriptionLimitRowId(provider, args.logins, args.providers)
  if (!rowId || !args.limits) return null
  const row = args.limits.providers.find((r) => r.id === rowId)
  if (!row) return null
  const win = pickRelevantWindow(row, args.modelId, args.now)
  if (!win) return null
  const tone = limitTone(win, row.status)
  const text = formatLimitGlance(win, args.now, row.status)
  const title = formatLimitTitle(row, args.now, args.cost)
  return {
    text,
    tone,
    title,
    ariaLabel: `${row.label} usage limit ${text}`,
    windowId: win.id,
    rowId: row.id,
  }
}

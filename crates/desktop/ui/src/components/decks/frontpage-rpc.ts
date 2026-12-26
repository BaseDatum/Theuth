// 249 §9.5 / §9.6 / §6.2: typed front-page wire shapes and optional RPC wrappers.
// Keeps all front-page RPC calls behind the generated bindings once they land on bd/main,
// with graceful fallback and injectable mock resolvers for dev fixtures and tests.

import { type AttachRef, frontpageRef } from '@/lib/attach'
import { parseFrontpageLink } from '@/lib/deep-links'
import { type DeckRpcCallOutcome, type DeckRpcClientLike, isDeckRpcMethodSupported, isMethodNotFoundError } from './deck-rpc'
import type { ScriptRevision } from './types'

// ---- Wire shapes (design 249 §9.6) ---------------------------------------------------------------------------------

export type FrontpageDeckSummary = {
  id: string
  title: string
}

export type FrontpageArticleCacheStatus = {
  status: string
  fetched_at: string
}

export type FrontpageStorySentence = {
  text: string
  items: string[]
}

export type FrontpageStoryItem = {
  ref: string
  title: string
  link: string
  feed: string
  published?: string | null
  summary?: string | null
  summary_only?: boolean
  article?: FrontpageArticleCacheStatus | null
}

export type FrontpageGetStoryOk = {
  status: 'ok'
  kind: 'story'
  ref: string
  deck: FrontpageDeckSummary
  edition: { n: number; at: string; model?: string | null }
  headline: string
  dek?: string | null
  sentences: FrontpageStorySentence[]
  items: FrontpageStoryItem[]
  history?: Array<{ edition: number; headline: string }>
}

export type FrontpageGetItemOk = {
  status: 'ok'
  kind: 'item'
  ref: string
  deck?: FrontpageDeckSummary
  title: string
  link: string
  alias_of?: string | null
  feeds: Array<{ name: string; url: string }>
  sources?: Array<{ feed: string; link: string; guid?: string; published?: string; updated?: string }>
  published?: string | null
  first_seen?: string | null
  summary?: string | null
  summary_only?: boolean
  cited_in?: Array<{ edition: number; at: string; section: string; story: string; sentence: string }>
  article?: FrontpageArticleCacheStatus | null
}

export type FrontpageGetEditionOk = {
  status: 'ok'
  kind: 'edition'
  ref?: string
  deck?: FrontpageDeckSummary
  n: number
  at: string
  model?: string | null
  cost_usd?: number | null
  lead?: { cluster: string; headline: string; dek?: string } | null
  stories?: Array<{ cluster: string; headline: string }>
  briefs?: Array<{ text: string; refs: string[] }>
  withheld?: number
}

export type FrontpageGetError = {
  status: 'not_found' | 'forbidden' | 'invalid_ref'
  ref: string
  why?: string
}

export type FrontpageGetResult =
  | FrontpageGetStoryOk
  | FrontpageGetItemOk
  | FrontpageGetEditionOk
  | FrontpageGetError

// ---- Settings / config wire shapes (design 249 §3.1, §3.2, §4.4, §6.2) --------------------------------------------

export type FrontPageWeight = 'less' | 'normal' | 'more'

export type FrontPageFeedOutcome =
  | 'ok'
  | 'not_modified'
  | 'rate_limited'
  | 'gone'
  | 'not_found'
  | 'forbidden'
  | 'server_error'
  | 'timeout'
  | 'not_a_feed'
  | 'parse_error'
  | 'too_large'
  | 'blocked'

export type FrontPageFeedRow = {
  id: string
  url: string
  title: string
  weight: FrontPageWeight
  muted: boolean
  outcome?: FrontPageFeedOutcome | string
  summary_only?: boolean
  items_24h?: number
  fail_count?: number
  next_try_at?: string | null
  dead_since?: string | null
  moved_to?: string | null
}

export type FrontPageLimits = {
  input_tokens: number
  output_tokens: number
  usd_per_edition: number
  usd_per_day: number
  editions_per_day: number
  min_gap_min: number
  window_hours: number
  max_items: number
}

export type FrontPageSpend = {
  day: string
  usd: number
  editions: number
  calls?: number
  cap_usd: number
  cap_editions?: number
  cap_calls?: number
}

export type FrontPageModelPricing = {
  id: string
  label: string
  provider?: string
  local?: boolean
  /** USD per 1M input tokens. */
  inputPerMillionUsd: number
  /** USD per 1M output tokens. */
  outputPerMillionUsd: number
  /** Optional subtitle (e.g. "my subagent model (claude-haiku-4.5)" or "(this Mac)"). */
  note?: string
  /** True for the "Default" option pointing at the user's subagent default. */
  isDefault?: boolean
}

export type FrontPageLastImport = {
  filename: string
  total: number
  skipped: number
  added: number
}

export type FrontPageConfigData = {
  feeds: FrontPageFeedRow[]
  model: string | null
  brief: string
  limits: FrontPageLimits
  spend: FrontPageSpend
  window_item_count?: number
  last_import?: FrontPageLastImport | null
}

export type DeckLimitsSetParams = {
  deck_id: string
  invoke_usd_per_day: number
  invoke_calls_per_day?: number
}

// ---- Local resolver hook (dev fixtures & tests) --------------------------------------------------------------------

export type FrontpageLocalResolver = (ref: string) => Promise<FrontpageGetResult | null> | FrontpageGetResult | null

let localResolver: FrontpageLocalResolver | null = null

/** Register a local resolver for `frontpage_get` (used by dev fixtures and unit tests when no engine RPC is live). */
export function setFrontpageLocalResolver(resolver: FrontpageLocalResolver | null): () => void {
  localResolver = resolver
  return () => {
    if (localResolver === resolver) localResolver = null
  }
}

// ---- RPC wrappers --------------------------------------------------------------------------------------------------

const FRONTPAGE_GET_METHODS = ['frontpage_get', 'frontpage.get'] as const

/**
 * Call the engine's `frontpage_get` (or `frontpage.get`) RPC if supported, falling back to a registered
 * local resolver (dev fixture / tests) or `{ supported: false }`.
 */
export async function frontpageGet(
  client: DeckRpcClientLike | null | undefined,
  ref: string,
): Promise<DeckRpcCallOutcome<FrontpageGetResult>> {
  if (localResolver) {
    const res = await localResolver(ref)
    if (res) return { supported: true, data: res }
  }
  if (!client) {
    return { supported: false, reason: 'RPC client unavailable' }
  }
  for (const method of FRONTPAGE_GET_METHODS) {
    if (!isDeckRpcMethodSupported(client, method)) continue
    try {
      const data = await client.call<FrontpageGetResult>(method, [{ ref }])
      return { supported: true, data }
    } catch (err) {
      if (isMethodNotFoundError(err)) continue
      throw err
    }
  }
  return { supported: false, reason: 'frontpage_get is not supported by this engine' }
}

/**
 * Owner-only RPC for updating host-enforced daily caps (`deck_limits_set`, 249 §6.2).
 * Falls back cleanly with `{ supported: false }` when the engine does not advertise it yet.
 */
export async function deckLimitsSet(
  client: DeckRpcClientLike | null | undefined,
  params: DeckLimitsSetParams,
): Promise<DeckRpcCallOutcome<Record<string, unknown>>> {
  if (!client) return { supported: false, reason: 'RPC client unavailable' }
  const method = 'deck_limits_set'
  if (!isDeckRpcMethodSupported(client, method)) {
    return { supported: false, reason: `${method} is not supported by this engine` }
  }
  try {
    const data = await client.call<Record<string, unknown>>(method, [params])
    return { supported: true, data }
  } catch (err) {
    if (isMethodNotFoundError(err)) {
      return { supported: false, reason: err instanceof Error ? err.message : `${method} not found` }
    }
    throw err
  }
}

/**
 * Re-propose a built-in template script (default `"front-page"`) on an existing Deck so a Deck
 * without a local script can be reviewed, approved, and resumed on this engine.
 */
export async function deckScriptReapplyTemplate(
  client: DeckRpcClientLike | null | undefined,
  deckId: string,
  template = 'front-page',
): Promise<DeckRpcCallOutcome<ScriptRevision>> {
  if (!client) return { supported: false, reason: 'RPC client unavailable' }
  const method = 'deck_script_reapply_template'
  if (!isDeckRpcMethodSupported(client, method)) {
    return { supported: false, reason: `${method} is not supported by this engine` }
  }
  try {
    const data = await client.call<ScriptRevision>(method, [deckId, template])
    return { supported: true, data }
  } catch (err) {
    if (isMethodNotFoundError(err)) {
      return { supported: false, reason: err instanceof Error ? err.message : `${method} not found` }
    }
    throw err
  }
}

// ---- Formatting & paste resolution ---------------------------------------------------------------------------------

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']

/** Format an ISO timestamp as `Dec 15 21:04` (item meta) or `14:05` (edition meta). */
export function formatFrontpageTimestamp(iso: string | null | undefined, mode: 'date-time' | 'time'): string {
  if (!iso) return ''
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return ''
  const hh = String(d.getHours()).padStart(2, '0')
  const mm = String(d.getMinutes()).padStart(2, '0')
  if (mode === 'time') return `${hh}:${mm}`
  return `${MONTHS[d.getMonth()]} ${d.getDate()} ${hh}:${mm}`
}

/** Convert a resolved `frontpage_get` (`status: 'ok'`) payload into a canonical `AttachRef` (249 §9.5). */
export function frontpageRefFromGetResult(
  result: FrontpageGetResult,
  fallbackDeckId?: string,
): AttachRef | null {
  if (result.status !== 'ok') return null
  const parsed = result.ref ? parseFrontpageLink(result.ref) : null
  const deckId = (result.deck?.id ?? parsed?.id ?? fallbackDeckId ?? '').trim()
  if (!deckId) return null
  const deckTitle = result.deck?.title ?? null

  if (result.kind === 'story') {
    const storyId = parsed?.anchor.type === 'story' ? parsed.anchor.id : ''
    if (!storyId) return null
    return frontpageRef({
      type: 'story',
      deckId,
      storyId,
      edition: result.edition?.n ?? parsed?.anchor.edition ?? null,
      title: result.headline,
      sourceCount: result.items?.length ?? null,
      deckTitle,
    })
  }
  if (result.kind === 'item') {
    const itemId = parsed?.anchor.type === 'item' ? parsed.anchor.id : ''
    if (!itemId) return null
    const feed = result.feeds?.[0]?.name ?? result.sources?.[0]?.feed ?? null
    const publishedLabel = formatFrontpageTimestamp(result.published ?? result.first_seen, 'date-time') || null
    return frontpageRef({
      type: 'item',
      deckId,
      itemId,
      title: result.title,
      feed,
      publishedLabel,
      deckTitle,
    })
  }
  if (result.kind === 'edition') {
    const storyCount = (result.lead ? 1 : 0) + (result.stories?.length ?? 0)
    const timeLabel = formatFrontpageTimestamp(result.at, 'time') || null
    return frontpageRef({
      type: 'edition',
      deckId,
      edition: result.n,
      timeLabel,
      storyCount,
      deckTitle,
    })
  }
  return null
}

/**
 * 249 §9.5 (Paste): when a plain-text paste is **strictly one** front-page link
 * (`theuth://decks/<deck>/(editions|stories|items)/…` or `/decks/…`), resolve its title via
 * `frontpage_get` and return an `AttachRef`. Returns `null` when the text is not a sole link or
 * does not resolve (so the composer keeps it as plain text).
 */
export async function resolveFrontpagePasteLink(
  rawText: string,
  client?: DeckRpcClientLike | null,
): Promise<AttachRef | null> {
  const trimmed = rawText.trim()
  if (!trimmed || /\s/.test(trimmed)) return null
  const parsed = parseFrontpageLink(trimmed)
  if (!parsed) return null
  try {
    const outcome = await frontpageGet(client, parsed.theuthUrl)
    if (!outcome.supported) return null
    return frontpageRefFromGetResult(outcome.data, parsed.id)
  } catch {
    return null
  }
}

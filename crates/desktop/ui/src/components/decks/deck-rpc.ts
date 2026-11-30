import { RpcError } from '@/rpc/client'
import { UnsupportedCapability } from '@/rpc/discovery'
import type { DeckRuntimeStatus, DeckSummary, ScriptRevision } from './types'

export type DeckRpcClientLike = {
  call<R>(method: string, params: unknown[]): Promise<R>
  discovery?: {
    phase: string
    document?: { methods?: Array<{ name: string }> } | null
  }
}

export type DeckScheduleSetParams = {
  deck_id: string
  interval_secs: number | null
  cron: string | null
}

export type DeckScheduleSetResult = {
  deck_id?: string
  interval_secs?: number | null
  cron?: string | null
  runtime?: DeckRuntimeStatus
  script?: ScriptRevision
}

export type DeckRpcCallOutcome<T> =
  | { supported: true; data: T }
  | { supported: false; reason: string }

export const MIN_DECK_INTERVAL_SECS = 5
export const MAX_DECK_INTERVAL_SECS = 86_400

const unsupportedByClient = new WeakMap<object, Set<string>>()

function markUnsupported(client: object, method: string): void {
  let set = unsupportedByClient.get(client)
  if (!set) {
    set = new Set()
    unsupportedByClient.set(client, set)
  }
  set.add(method)
}

/** True when an RPC failure indicates the server does not implement the method yet. */
export function isMethodNotFoundError(err: unknown): boolean {
  if (err instanceof UnsupportedCapability) return true
  if (err instanceof RpcError && err.code === -32601) return true
  if (typeof err === 'object' && err !== null) {
    const rec = err as { code?: unknown; name?: unknown; message?: unknown }
    if (rec.code === -32601) return true
    if (rec.name === 'UnsupportedCapability') return true
    if (typeof rec.message === 'string' && /method not found|unknown method|does not support/i.test(rec.message)) {
      return true
    }
  }
  return false
}

/**
 * Check whether the connected server advertises `method` (or hasn't rejected it as unsupported).
 * Returns `false` when discovery is ready and omits `method`, or after a `-32601` / `UnsupportedCapability` error.
 */
export function isDeckRpcMethodSupported(
  client: DeckRpcClientLike | null | undefined,
  method: string,
): boolean {
  if (!client) return false
  if (unsupportedByClient.get(client)?.has(method)) return false
  const disc = client.discovery
  if (disc && disc.phase === 'ready' && disc.document && Array.isArray(disc.document.methods)) {
    return disc.document.methods.some((m) => m.name === method)
  }
  return true
}

/** Reset cached unsupported-method state for a client (primarily for tests). */
export function resetDeckRpcSupport(client?: object | null): void {
  if (client) unsupportedByClient.delete(client)
}

async function callOptionalDeckMethod<T>(
  client: DeckRpcClientLike | null | undefined,
  method: string,
  params: unknown[],
): Promise<DeckRpcCallOutcome<T>> {
  if (!client) {
    return { supported: false, reason: 'RPC client unavailable' }
  }
  if (!isDeckRpcMethodSupported(client, method)) {
    return { supported: false, reason: `${method} is not supported by this engine` }
  }
  try {
    const data = await client.call<T>(method, params)
    return { supported: true, data }
  } catch (err) {
    if (isMethodNotFoundError(err)) {
      markUnsupported(client, method)
      return {
        supported: false,
        reason: err instanceof Error ? err.message : `${method} not found`,
      }
    }
    throw err
  }
}

/**
 * Owner-only RPC: change the approved script's cadence without requiring code re-review.
 * Contract: `deck_schedule_set {deck_id, interval_secs: int|null, cron: string|null}` (bounds 5 s – 24 h).
 */
export async function deckScheduleSet(
  client: DeckRpcClientLike | null | undefined,
  params: DeckScheduleSetParams,
): Promise<DeckRpcCallOutcome<DeckScheduleSetResult>> {
  if (params.interval_secs !== null) {
    const n = Math.trunc(params.interval_secs)
    if (!Number.isFinite(n) || n < MIN_DECK_INTERVAL_SECS || n > MAX_DECK_INTERVAL_SECS) {
      throw new Error(
        `Interval must be between ${MIN_DECK_INTERVAL_SECS} seconds and ${MAX_DECK_INTERVAL_SECS} seconds (24 hours).`,
      )
    }
  }
  const interval = params.interval_secs === null ? null : Math.trunc(params.interval_secs)
  const cron = params.cron?.trim() ? params.cron.trim() : null
  return callOptionalDeckMethod<DeckScheduleSetResult>(client, 'deck_schedule_set', [
    params.deck_id,
    interval,
    cron,
  ])
}

/**
 * Owner-only RPC: permanently delete an archived section (backend refuses live sections).
 * Contract: `deck_section_delete {deck_id, section_id}`.
 */
export async function deckSectionDelete(
  client: DeckRpcClientLike | null | undefined,
  deckId: string,
  sectionId: string,
): Promise<DeckRpcCallOutcome<{ deleted?: boolean }>> {
  return callOptionalDeckMethod<{ deleted?: boolean }>(client, 'deck_section_delete', [
    deckId,
    sectionId,
  ])
}

/**
 * Owner-only RPC: permanently delete all archived sections in a Deck.
 * Contract: `deck_archived_purge {deck_id}`.
 */
export async function deckArchivedPurge(
  client: DeckRpcClientLike | null | undefined,
  deckId: string,
): Promise<DeckRpcCallOutcome<{ purged?: number }>> {
  return callOptionalDeckMethod<{ purged?: number }>(client, 'deck_archived_purge', [deckId])
}

export type DeckPinSetParams = {
  deck_id: string
  pinned: boolean
  icon?: string | null
  color?: string | null
  label?: string | null
  order?: number | null
}

/**
 * Owner-only RPC: pin or unpin a Deck in the left sidebar (persisted in `deck_meta`).
 * Contract: `deck_pin_set {deck_id, pinned, icon?, color?, label?, order?}`.
 */
export async function deckPinSet(
  client: DeckRpcClientLike | null | undefined,
  params: DeckPinSetParams,
): Promise<DeckRpcCallOutcome<DeckSummary>> {
  return callOptionalDeckMethod<DeckSummary>(client, 'deck_pin_set', [
    params.deck_id,
    params.pinned,
    params.icon ?? null,
    params.color ?? null,
    params.label ?? null,
    params.order ?? null,
  ])
}

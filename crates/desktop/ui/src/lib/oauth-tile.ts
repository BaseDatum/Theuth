// Client-side lifecycle for harness-started OAuth sign-ins opened in theuth's browser tile (`artifact.oauth-tile@1`).
//
// Engine contract (`crates/oauth/src/tile.rs`, `crates/artifact/src/oauth_tile.rs`):
// - Engine publishes `OauthTile` (`phase: "open"`) + `WebViewOpened` (`id: flow`, `call_id: "oauth:<flow>"`).
// - Client shows a `show_web`-style tile at `url`, labelled `"Sign in to <host>"` with a Cancel button.
// - Pressing Cancel sends `oauth_cancel(flow)`; closing the tile sends `oauth_tile_report(flow, { kind: "closed" })`.
// - Navigation / page state is checked against the embedded-browser refusal table (`REFUSALS`, including Google
//   `disallowed_useragent` in the URL, title, or page body) and reported via `oauth_tile_report(flow, { kind: "refused", reason })`
//   or `oauth_tile_report(flow, { kind: "page", url, title })`.
// - `phase: "fallback"` closes the tile (without reporting `closed`) and shows the engine's one-line fallback notice;
//   on iOS local engine, opens `openAuthBrowser` since the embedded iOS engine cannot spawn Safari on its own.
// - `phase: "signed_in"` shows `"Signed in"`, then auto-closes the tile after `SIGNED_IN_CLOSE_MS`.
// - `phase: "failed"` / `"cancelled"` closes the tile (and shows the error notice when `failed` carries one).

import { create } from 'zustand'
import { isMobileLayout } from '@/hooks/use-mobile'
import { LOCAL, useEngines } from '@/link/engines'
import { notify } from '@/lib/notify'
import { closeWeb, placeOauthWeb, usePanes } from '@/lib/panes'
import { isIos } from '@/lib/platform'
import { openAuthBrowser } from '@/lib/tauri'
import * as native from '@/lib/web-view-native'
import { onWebViewClosed, onWebViewState, useWebViews } from '@/lib/web-views'
import type { OauthTile, OauthTilePhase } from '@/rpc/bindings/event.artifact_2eoauth_2dtile.receiver'
import type { OauthTileReport } from '@/rpc/bindings/method.artifact.input'
import { ready, supports } from '@/rpc/discovery'
import type { ConnectionApi } from '@/store/connection'

/** Delay after showing "Signed in" before auto-closing the sign-in tile. */
export const SIGNED_IN_CLOSE_MS = 1200

/** How long the one-line fallback notice banner stays visible before auto-dismissing. */
export const FALLBACK_NOTICE_MS = 10_000

export const OAUTH_FLOW_PREFIX = 'oauth-'

export type RefusalField = 'url' | 'title' | 'page'

export type OauthRefusalPattern = {
  field: RefusalField
  needle: string
  reason: string
}

/**
 * Mirrors `crates/oauth/src/tile.rs::REFUSALS` plus page-body detection (e.g. Google `disallowed_useragent`
 * rendered in the page body even when the address or title omits it).
 */
export const OAUTH_REFUSALS: readonly OauthRefusalPattern[] = [
  {
    field: 'url',
    needle: 'disallowed_useragent',
    reason: 'the identity provider refused the embedded browser (disallowed_useragent)',
  },
  {
    field: 'url',
    needle: 'accounts.google.com/signin/rejected',
    reason: 'Google refused to sign in inside the embedded browser',
  },
  {
    field: 'title',
    needle: 'disallowed_useragent',
    reason: 'the identity provider refused the embedded browser (disallowed_useragent)',
  },
  {
    field: 'title',
    needle: 'browser or app may not be secure',
    reason: 'Google refused to sign in inside the embedded browser',
  },
  {
    field: 'title',
    needle: "couldn't sign you in",
    reason: 'Google refused to sign in inside the embedded browser',
  },
  {
    field: 'title',
    needle: 'unsupported browser',
    reason: 'the identity provider does not support the embedded browser',
  },
  {
    field: 'page',
    needle: 'disallowed_useragent',
    reason: 'the identity provider refused the embedded browser (disallowed_useragent)',
  },
  {
    field: 'page',
    needle: 'browser or app may not be secure',
    reason: 'Google refused to sign in inside the embedded browser',
  },
  {
    field: 'page',
    needle: "couldn't sign you in",
    reason: 'Google refused to sign in inside the embedded browser',
  },
  {
    field: 'page',
    needle: 'unsupported browser',
    reason: 'the identity provider does not support the embedded browser',
  },
]

/** First refusal reason matching `url`, `title`, or optional `pageText`, or `null`. */
export function detectOauthRefusal(url: string, title: string, pageText = ''): string | null {
  const u = url.toLowerCase()
  const t = title.toLowerCase()
  const p = pageText.toLowerCase()
  for (const r of OAUTH_REFUSALS) {
    const seen = r.field === 'url' ? u : r.field === 'title' ? t : p
    if (seen && seen.includes(r.needle)) return r.reason
  }
  return null
}

/** Host of `url` (e.g. `accounts.google.com`), falling back to `label` when `url` has no host. */
export function oauthHost(url: string, fallback: string): string {
  try {
    const h = new URL(url).host
    if (h) return h
  } catch {
    // malformed URL: fall back to label
  }
  return fallback
}

/** Sign-in tile label: `"Sign in to <host>"`. */
export function oauthTileTitle(url: string, label: string): string {
  return `Sign in to ${oauthHost(url, label)}`
}

/** Whether a `WebViewOpened` event belongs to an engine-started OAuth tile flow. */
export function isOauthWebView(e: { id: string; call_id?: string }): boolean {
  return (e.call_id !== undefined && e.call_id.startsWith('oauth:')) || e.id.startsWith(OAUTH_FLOW_PREFIX)
}

export type OauthFlow = {
  flow: string
  label: string
  url: string
  title: string
  phase: OauthTilePhase
  notice: string | null
}

export type OauthFallbackNotice = {
  flow: string
  text: string
}

type OauthTilesStore = {
  flows: Record<string, OauthFlow>
  activeFlow: string | null
  fallbackNotice: OauthFallbackNotice | null
  dismissFallbackNotice(): void
}

export const useOauthTiles = create<OauthTilesStore>()((set) => ({
  flows: {},
  activeFlow: null,
  fallbackNotice: null,
  dismissFallbackNotice() {
    clearFallbackTimer()
    set({ fallbackNotice: null })
  },
}))

type ConnState = ReturnType<ConnectionApi['getState']>

let conn: ConnectionApi | null = null
const closeTimers = new Map<string, ReturnType<typeof setTimeout>>()
const reportedClose = new Set<string>()
const reportedRefusal = new Set<string>()
const lastReportedPage = new Map<string, string>()
let fallbackTimer: ReturnType<typeof setTimeout> | undefined

function clearCloseTimer(flow: string): void {
  const t = closeTimers.get(flow)
  if (t !== undefined) {
    clearTimeout(t)
    closeTimers.delete(flow)
  }
}

function clearFallbackTimer(): void {
  if (fallbackTimer !== undefined) {
    clearTimeout(fallbackTimer)
    fallbackTimer = undefined
  }
}

function canCall(s: ConnState | undefined, method: 'oauth_cancel' | 'oauth_tile_report'): s is ConnState & { api: NonNullable<ConnState['api']> } {
  return s !== undefined && s.state === 'open' && s.api !== null && ready(s.discovery) && supports(s.discovery, { methods: [method] })
}

function removeFlow(flow: string): void {
  clearCloseTimer(flow)
  lastReportedPage.delete(flow)
  const { flows, activeFlow } = useOauthTiles.getState()
  if (!(flow in flows)) return
  const { [flow]: _, ...rest } = flows
  const nextActive =
    activeFlow === flow
      ? (Object.values(rest).find((f) => f.phase === 'open' || f.phase === 'signed_in')?.flow ?? null)
      : activeFlow
  useOauthTiles.setState({ flows: rest, activeFlow: nextActive })
}

/** Close the web view tile without emitting a `closed` report back to the engine. */
function closeOauthViewQuietly(flow: string): void {
  reportedClose.add(flow)
  closeWeb(flow)
}

/** Apply an `OauthTile` lifecycle event from the engine (`artifact.oauth-tile@1`). */
export function handleOauthTileEvent(event: OauthTile): void {
  const { flow, label, url, phase } = event
  const notice = event.notice ?? null
  clearCloseTimer(flow)

  if (phase === 'open') {
    reportedClose.delete(flow)
    reportedRefusal.delete(flow)
    lastReportedPage.delete(flow)
    const title = oauthTileTitle(url, label)
    const entry: OauthFlow = { flow, label, url, title, phase: 'open', notice: null }
    useOauthTiles.setState((s) => ({
      flows: { ...s.flows, [flow]: entry },
      activeFlow: flow,
    }))
    useWebViews.getState().open({ id: flow, session: '', url, title })
    // When a desktop/iPad workspace is mounted, tile it beside the active pane (show_web style).
    // On Settings/other full-screen routes or on a phone, `OauthTileHost` renders the tile directly.
    if (!isMobileLayout() && usePanes.getState().ws !== null) {
      placeOauthWeb(flow)
    }
    return
  }

  if (phase === 'signed_in') {
    const existing = useOauthTiles.getState().flows[flow]
    const title = existing?.title ?? oauthTileTitle(url, label)
    const entry: OauthFlow = { flow, label, url, title, phase: 'signed_in', notice }
    reportedClose.add(flow)
    useOauthTiles.setState((s) => ({
      flows: { ...s.flows, [flow]: entry },
      activeFlow: s.activeFlow ?? flow,
    }))
    // Auto-close after showing "Signed in".
    const timer = setTimeout(() => {
      closeTimers.delete(flow)
      closeOauthViewQuietly(flow)
      removeFlow(flow)
    }, SIGNED_IN_CLOSE_MS)
    closeTimers.set(flow, timer)
    return
  }

  if (phase === 'fallback') {
    const text = notice?.trim() || `${label}: opened the sign-in in your browser instead`
    closeOauthViewQuietly(flow)
    removeFlow(flow)
    clearFallbackTimer()
    useOauthTiles.setState({ fallbackNotice: { flow, text } })
    fallbackTimer = setTimeout(() => {
      fallbackTimer = undefined
      if (useOauthTiles.getState().fallbackNotice?.flow === flow) {
        useOauthTiles.setState({ fallbackNotice: null })
      }
    }, FALLBACK_NOTICE_MS)
    notify.warning(text, { id: `oauth:${flow}` })
    // On iOS with the embedded local engine, Rust cannot spawn Safari directly: open the in-app auth browser.
    if (isIos() && useEngines.getState().active === LOCAL) {
      void openAuthBrowser(url, false)
    }
    return
  }

  if (phase === 'failed') {
    closeOauthViewQuietly(flow)
    removeFlow(flow)
    if (notice?.trim()) {
      notify.error(notice.trim(), { id: `oauth:${flow}` })
    }
    return
  }

  // `cancelled`
  closeOauthViewQuietly(flow)
  removeFlow(flow)
}

/** Press Cancel on the sign-in tile: closes the tile and calls `oauth_cancel(flow)`. */
export async function cancelOauthTile(flow: string): Promise<boolean> {
  const already = reportedClose.has(flow)
  reportedClose.add(flow)
  closeWeb(flow)
  removeFlow(flow)
  if (already) return false
  const s = conn?.getState()
  if (!canCall(s, 'oauth_cancel')) return false
  try {
    return await s.api.oauth_cancel(flow)
  } catch {
    return false
  }
}

/** Send an `oauth_tile_report` RPC using the exact generated bindings. */
export async function sendOauthTileReport(flow: string, report: OauthTileReport): Promise<boolean> {
  const s = conn?.getState()
  if (!canCall(s, 'oauth_tile_report')) return false
  try {
    return await s.api.oauth_tile_report(flow, report)
  } catch {
    return false
  }
}

/** User closed the sign-in tile (X button, tab close, ⌘W): reports `{ kind: 'closed' }` to the engine once. */
export async function reportOauthTileClosed(flow: string): Promise<boolean> {
  const existing = useOauthTiles.getState().flows[flow]
  if (!existing || existing.phase !== 'open' || reportedClose.has(flow)) {
    removeFlow(flow)
    return false
  }
  reportedClose.add(flow)
  removeFlow(flow)
  return sendOauthTileReport(flow, { kind: 'closed' })
}

/** Report an embedded-browser refusal once for `flow`. */
export async function reportOauthTileRefused(flow: string, reason: string): Promise<boolean> {
  const existing = useOauthTiles.getState().flows[flow]
  if (!existing || existing.phase !== 'open' || reportedRefusal.has(flow)) return false
  reportedRefusal.add(flow)
  return sendOauthTileReport(flow, { kind: 'refused', reason })
}

const PAGE_PROBE_SOURCE = 'return typeof document !== "undefined" && document.body ? String(document.body.innerText || "").slice(0, 4000) : ""'

/** Inspect a web-view state update for an active OAuth tile: detect refusals and report page/refused to the engine. */
export async function reportOauthTileState(flow: string, url: string, title: string, loading: boolean): Promise<boolean> {
  const existing = useOauthTiles.getState().flows[flow]
  if (!existing || existing.phase !== 'open' || reportedRefusal.has(flow)) return false

  const matched = detectOauthRefusal(url, title)
  if (matched) {
    return reportOauthTileRefused(flow, matched)
  }

  let sent = false
  const pageKey = `${url}\0${title}`
  if (lastReportedPage.get(flow) !== pageKey) {
    lastReportedPage.set(flow, pageKey)
    sent = await sendOauthTileReport(flow, { kind: 'page', url, title })
  }

  // After a page finishes loading on a native webview, inspect visible page text once for embedded-browser refusals
  // (e.g. Google `disallowed_useragent` in the body text). Best effort; ignored where `web_view_call` is unsupported.
  if (!loading && !reportedRefusal.has(flow) && native.holds(flow)) {
    try {
      const text = await native.viewCall(flow, 'script', {
        world: 'isolated',
        source: PAGE_PROBE_SOURCE,
        timeout_ms: 1500,
      })
      if (typeof text === 'string' && text.length > 0) {
        const bodyReason = detectOauthRefusal('', '', text)
        if (bodyReason) {
          return reportOauthTileRefused(flow, bodyReason)
        }
      }
    } catch {
      // ignore unsupported platforms or closed webviews
    }
  }

  return sent
}

/** Bind the active engine connection and web-view close/state hooks for OAuth tiles. */
export function bindOauthTileConnection(connection: ConnectionApi): () => void {
  conn = connection
  const offClose = onWebViewClosed((id) => {
    void reportOauthTileClosed(id)
  })
  const offState = onWebViewState((id, url, title, loading) => {
    void reportOauthTileState(id, url, title, loading)
  })
  return () => {
    offClose()
    offState()
    if (conn === connection) conn = null
  }
}

/** Clear all in-memory OAuth tile state and timers (engine switch or test teardown). */
export function resetOauthTiles(): void {
  for (const timer of closeTimers.values()) clearTimeout(timer)
  closeTimers.clear()
  clearFallbackTimer()
  reportedClose.clear()
  reportedRefusal.clear()
  lastReportedPage.clear()
  useOauthTiles.setState({ flows: {}, activeFlow: null, fallbackNotice: null })
}

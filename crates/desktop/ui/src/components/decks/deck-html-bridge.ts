import { MAX_DEEP_LINK_CHARS, parseDeepLink } from '@/lib/deep-links'
import {
  captureFrameSnapshotInDom,
  MAX_SNAPSHOT_PNG_BASE64,
  MAX_SNAPSHOT_SVG_CHARS,
} from './deck-html-snapshot'

/**
 * Strict iframe sandbox attribute for Deck HTML sections:
 * - NO `allow-same-origin` (opaque origin, cannot touch host DOM/storage/cookies)
 * - NO `allow-forms` (no form exfiltration)
 * - NO `allow-popups` / `allow-top-navigation`
 */
export const DECK_HTML_SANDBOX = 'allow-scripts'

/**
 * Strict CSP enforced both via `theuth-page` HTTP header (`profile: "deck"`)
 * AND injected `<meta http-equiv="Content-Security-Policy">` (for non-Tauri `srcDoc` fallback
 * and defense-in-depth).
 *
 * Exact CSP policy (unchanged — zero relaxation required for `window.theuthDeck` or `:root` theme vars):
 * - `default-src 'none'` — deny all unmentioned resource types by default.
 * - `connect-src 'none'` — block `fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource`, `sendBeacon`.
 * - `form-action 'none'` — block form submissions (defense-in-depth alongside `sandbox="allow-scripts"`).
 * - `base-uri 'none'` — block `<base>` URL hijacking.
 * - `object-src 'none'`, `frame-src 'none'`, `child-src 'none'`, `worker-src 'none'`, `media-src 'none'` —
 *   block plugins, nested iframes, workers, and external media.
 * - `img-src data:; font-src data:` — allow inline base64 data URIs only; block external URLs/beacons.
 * - `style-src 'unsafe-inline'` — permits the host-injected `:root` theme `<style>` block and inline author CSS
 *   without permitting external stylesheets.
 * - `script-src 'unsafe-inline'` — permits the host-injected `window.theuthDeck` bridge `<script>` (placed first
 *   in `<head>`) and inline author `<script>` blocks without permitting external script URLs or `eval`.
 *
 * Navigation boundary note:
 * - In Tauri desktop/iOS, Deck HTML sections are NEVER rendered with `srcDoc`; they load ONLY
 *   from `theuth-page` with the immutable `DeckStrict` HTTP CSP + `X-DNS-Prefetch-Control: off`.
 * - Outside Tauri (plain web/relay browser fallback), `srcDoc` enforces this `<meta>` CSP,
 *   strips `<base>`, `<meta http-equiv=...>`, and `<noscript>`, and intercepts link clicks and
 *   form submissions in capture phase. Top-level and popup navigations are blocked by the
 *   `sandbox="allow-scripts"` iframe boundary (though in-frame `location` mutations cannot be
 *   fully prevented by `<meta>` CSP alone without a server-enforced navigation policy).
 */
export const DECK_HTML_CSP =
  "default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; media-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'"

export const DECK_BRIDGE_CHANNEL = 'theuth-deck'

/** Exact theme CSS custom properties injected into the HTML section's `:root` and synced on theme change. */
export const DECK_HTML_THEME_VARS = [
  '--background',
  '--foreground',
  '--muted',
  '--muted-foreground',
  '--card',
  '--border',
  '--primary',
  '--accent',
  '--chart-1',
  '--chart-2',
  '--chart-3',
  '--chart-4',
  '--chart-5',
  '--chart-6',
  '--radius',
  '--font-sans',
  '--font-mono',
] as const

export type DeckHtmlThemeVar = (typeof DECK_HTML_THEME_VARS)[number]

const SAFE_CSS_VALUE_RE = /^[^<>\\{}]+$/

/** Sanitize a theme CSS variable map to only the contract's allowed `--*` names with safe values. */
export function sanitizeDeckThemeVars(
  raw?: Record<string, string> | null,
): Record<string, string> {
  const out: Record<string, string> = {}
  if (!raw) return out
  for (const name of DECK_HTML_THEME_VARS) {
    const val = raw[name]
    if (typeof val === 'string') {
      const trimmed = val.trim()
      if (trimmed && trimmed.length <= 256 && SAFE_CSS_VALUE_RE.test(trimmed)) {
        out[name] = trimmed
      }
    }
  }
  return out
}

/** Build the host-injected `<style>` CSS rules setting `:root` theme variables and clean baseline framing. */
export function buildDeckHtmlThemeCss(vars?: Record<string, string> | null): string {
  const clean = sanitizeDeckThemeVars(vars)
  const decls = Object.entries(clean)
    .map(([k, v]) => `  ${k}: ${v};`)
    .join('\n')
  const rootRule = decls ? `:root {\n${decls}\n}\n` : ''
  return `${rootRule}html, body { margin: 0; background: transparent; color: var(--foreground, inherit); font-family: var(--font-sans, ui-sans-serif, system-ui, sans-serif); }`
}

const MAX_ACTION_ARGS_DEPTH = 8
const MAX_ACTION_ARGS_NODES = 200
const MAX_ACTION_ARGS_BYTES = 16 * 1024
const MAX_GUEST_ERROR_CHARS = 1000
const FORBIDDEN_KEYS = new Set(['__proto__', 'constructor', 'prototype'])

export const GUEST_ACTION_WINDOW_MS = 2_000
export const GUEST_ACTION_MAX_PER_WINDOW = 5

export const DECK_HTML_MIN_HEIGHT = 80
export const DECK_HTML_MAX_HEIGHT = 2000
export const DECK_HTML_COMPACT_MIN_HEIGHT = 80
export const DECK_HTML_COMPACT_MAX_HEIGHT = 420

const REQUEST_ID_RE = /^[A-Za-z0-9_.:-]{1,128}$/

/** Clamp a guest-reported iframe height to safe host bounds (respecting optional section `height` cap 80–2000 px). */
export function clampDeckHtmlHeight(
  height: unknown,
  compact = false,
  sectionMaxHeight?: number | null,
): number | null {
  if (typeof height !== 'number' || !Number.isFinite(height) || height <= 0) return null
  const min = compact ? DECK_HTML_COMPACT_MIN_HEIGHT : DECK_HTML_MIN_HEIGHT
  const defaultMax = compact ? DECK_HTML_COMPACT_MAX_HEIGHT : DECK_HTML_MAX_HEIGHT
  let max = defaultMax
  if (
    typeof sectionMaxHeight === 'number' &&
    Number.isFinite(sectionMaxHeight) &&
    sectionMaxHeight >= DECK_HTML_MIN_HEIGHT
  ) {
    const cappedSection = Math.min(Math.round(sectionMaxHeight), DECK_HTML_MAX_HEIGHT)
    max = compact ? Math.min(cappedSection, DECK_HTML_COMPACT_MAX_HEIGHT) : cappedSection
  }
  return Math.max(min, Math.min(max, Math.round(height)))
}

export type DeckHtmlSnapshotIntent = {
  kind: 'snapshot'
  id: string
  png_base64?: string
  svg?: string
  width?: number
  height?: number
  error?: string
  errors?: string[]
}

/**
 * Narrow guest-to-host intent protocol for Deck HTML sections.
 * Runtime stream controls (`start`/`pause`/`resume`/`stop`/`run_once`) are strictly
 * host-controlled and NEVER accepted from unapproved guest HTML.
 */
export type DeckGuestIntent =
  | { kind: 'ready' }
  | { kind: 'height'; px: number }
  | { kind: 'resize'; height: number }
  | { kind: 'error'; message: string; line?: number; source?: string }
  | { kind: 'action'; action: string; args: Record<string, unknown>; requestId?: string }
  | { kind: 'open'; url: string }
  | DeckHtmlSnapshotIntent

/** Generate a cryptographically random 128-bit hex nonce (never falls back to `Math.random`). */
export function generateDeckNonce(): string {
  const c = typeof globalThis !== 'undefined' ? globalThis.crypto : undefined
  if (!c || typeof c.getRandomValues !== 'function') {
    throw new Error('Cryptographic RNG (crypto.getRandomValues) is required for Deck HTML nonces')
  }
  const bytes = new Uint8Array(16)
  c.getRandomValues(bytes)
  let hex = ''
  for (let i = 0; i < bytes.length; i++) {
    hex += bytes[i]!.toString(16).padStart(2, '0')
  }
  return hex
}

/**
 * Escape JSON safely for embedding inside `<script>` tags so no value (including a nonce or payload)
 * can break out with `</script>`, `<!--`, or JS line separators.
 */
export function serializeSafeJson(value: unknown): string {
  const json = JSON.stringify(value ?? null)
  if (json === undefined) return 'null'
  return json
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false
  const proto = Object.getPrototypeOf(value)
  return proto === Object.prototype || proto === null
}

type JsonBudget = { nodes: number; chars: number }

function clonePlainJsonValue(
  value: unknown,
  depth: number,
  ancestors: Set<object>,
  budget: JsonBudget,
): { ok: true; value: unknown } | { ok: false } {
  if (depth > MAX_ACTION_ARGS_DEPTH) return { ok: false }
  budget.nodes += 1
  if (budget.nodes > MAX_ACTION_ARGS_NODES) return { ok: false }

  if (value === null || typeof value === 'boolean') {
    budget.chars += 5
    return budget.chars <= MAX_ACTION_ARGS_BYTES ? { ok: true, value } : { ok: false }
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return { ok: false }
    budget.chars += String(value).length + 1
    return budget.chars <= MAX_ACTION_ARGS_BYTES ? { ok: true, value } : { ok: false }
  }
  if (typeof value === 'string') {
    budget.chars += value.length + 2
    return budget.chars <= MAX_ACTION_ARGS_BYTES ? { ok: true, value } : { ok: false }
  }
  if (typeof value !== 'object') {
    // Reject bigint, symbol, function, undefined
    return { ok: false }
  }
  if (ancestors.has(value)) return { ok: false }

  if (Array.isArray(value)) {
    ancestors.add(value)
    const out: unknown[] = []
    for (let i = 0; i < value.length; i++) {
      if (!Object.prototype.hasOwnProperty.call(value, i)) {
        ancestors.delete(value)
        return { ok: false }
      }
      const item = clonePlainJsonValue(value[i], depth + 1, ancestors, budget)
      if (!item.ok) {
        ancestors.delete(value)
        return { ok: false }
      }
      out.push(item.value)
    }
    ancestors.delete(value)
    return { ok: true, value: out }
  }

  if (!isPlainObject(value)) {
    // Reject Date, Map, Set, RegExp, Blob, ArrayBuffer, typed arrays, class instances, etc.
    return { ok: false }
  }

  // Reject any own symbol properties or forbidden prototype-pollution property names.
  if (Object.getOwnPropertySymbols(value).length > 0) return { ok: false }
  const names = Object.getOwnPropertyNames(value)
  for (const name of names) {
    if (FORBIDDEN_KEYS.has(name)) return { ok: false }
  }

  ancestors.add(value)
  const out: Record<string, unknown> = {}
  for (const key of Object.keys(value)) {
    if (FORBIDDEN_KEYS.has(key)) {
      ancestors.delete(value)
      return { ok: false }
    }
    budget.chars += key.length + 4
    if (budget.chars > MAX_ACTION_ARGS_BYTES) {
      ancestors.delete(value)
      return { ok: false }
    }
    const child = clonePlainJsonValue(value[key], depth + 1, ancestors, budget)
    if (!child.ok) {
      ancestors.delete(value)
      return { ok: false }
    }
    out[key] = child.value
  }
  ancestors.delete(value)
  return { ok: true, value: out }
}

function sanitizePlainJsonObject(raw: unknown): Record<string, unknown> | null {
  if (!isPlainObject(raw)) return null
  const res = clonePlainJsonValue(raw, 0, new Set(), { nodes: 0, chars: 0 })
  if (!res.ok || !isPlainObject(res.value)) return null
  try {
    const serialized = JSON.stringify(res.value)
    if (serialized === undefined || serialized.length > MAX_ACTION_ARGS_BYTES) return null
  } catch {
    return null
  }
  return res.value
}

/**
 * Strict host-side message validator for Deck HTML guest iframes.
 * Rejects empty nonces, non-plain/cyclic/oversized/BigInt/`__proto__` payloads,
 * runtime `control` ops, and anything outside the narrow declared Deck intent protocol.
 */
export function parseDeckGuestIntent(raw: unknown, expectedNonce: string): DeckGuestIntent | null {
  if (typeof expectedNonce !== 'string' || expectedNonce.trim().length === 0) return null
  if (!isPlainObject(raw)) return null
  const msg = raw
  if (msg.channel !== DECK_BRIDGE_CHANNEL) return null
  if (typeof msg.nonce !== 'string' || msg.nonce !== expectedNonce) return null

  if (msg.kind === 'ready') {
    return { kind: 'ready' }
  }

  if (msg.kind === 'height') {
    if (typeof msg.px !== 'number' || !Number.isFinite(msg.px) || msg.px <= 0) {
      return null
    }
    return { kind: 'height', px: Math.round(msg.px) }
  }

  if (msg.kind === 'resize') {
    if (typeof msg.height !== 'number' || !Number.isFinite(msg.height) || msg.height <= 0) {
      return null
    }
    return { kind: 'resize', height: Math.round(msg.height) }
  }

  if (msg.kind === 'error') {
    if (typeof msg.message !== 'string' || !msg.message.trim()) return null
    const message = msg.message.trim().slice(0, MAX_GUEST_ERROR_CHARS)
    const line =
      typeof msg.line === 'number' && Number.isFinite(msg.line) && msg.line > 0
        ? Math.trunc(msg.line)
        : undefined
    const source =
      typeof msg.source === 'string' && msg.source.trim()
        ? msg.source.trim().slice(0, 32)
        : undefined
    return { kind: 'error', message, ...(line !== undefined ? { line } : {}), ...(source ? { source } : {}) }
  }

  if (msg.kind === 'action') {
    if (typeof msg.action !== 'string') return null
    const action = msg.action.trim()
    if (!action || action.length > 120 || !/^[a-zA-Z0-9_.-]+$/.test(action)) return null
    let requestId: string | undefined
    if (msg.requestId !== undefined) {
      if (typeof msg.requestId !== 'string' || !REQUEST_ID_RE.test(msg.requestId)) return null
      requestId = msg.requestId
    }
    const cleanArgs = sanitizePlainJsonObject(msg.args === undefined ? {} : msg.args)
    if (!cleanArgs) return null
    return requestId
      ? { kind: 'action', action, args: cleanArgs, requestId }
      : { kind: 'action', action, args: cleanArgs }
  }

  if (msg.kind === 'snapshot') {
    if (typeof msg.id !== 'string' || !REQUEST_ID_RE.test(msg.id)) return null
    let errors: string[] | undefined
    if (Array.isArray(msg.errors)) {
      const cleaned: string[] = []
      for (const item of msg.errors) {
        if (cleaned.length >= 10) break
        if (typeof item === 'string' && item.trim()) {
          cleaned.push(item.trim().slice(0, MAX_GUEST_ERROR_CHARS))
        }
      }
      if (cleaned.length > 0) errors = cleaned
    }
    if (typeof msg.error === 'string' && msg.error.trim()) {
      return {
        kind: 'snapshot',
        id: msg.id,
        error: msg.error.trim().slice(0, MAX_GUEST_ERROR_CHARS),
        ...(errors ? { errors } : {}),
      }
    }
    const width =
      typeof msg.width === 'number' && Number.isFinite(msg.width) && msg.width > 0
        ? Math.min(16000, Math.round(msg.width))
        : null
    const height =
      typeof msg.height === 'number' && Number.isFinite(msg.height) && msg.height > 0
        ? Math.min(16000, Math.round(msg.height))
        : null
    if (width === null || height === null) return null

    if (typeof msg.png_base64 === 'string' && msg.png_base64.length > 0) {
      const b64 = msg.png_base64.trim()
      if (b64.length === 0 || b64.length > MAX_SNAPSHOT_PNG_BASE64) return null
      if (!/^[A-Za-z0-9+/]+=*$/.test(b64)) return null
      return {
        kind: 'snapshot',
        id: msg.id,
        png_base64: b64,
        width,
        height,
        ...(errors ? { errors } : {}),
      }
    }

    if (typeof msg.svg === 'string' && msg.svg.length > 0) {
      const svg = msg.svg.trim()
      if (svg.length === 0 || svg.length > MAX_SNAPSHOT_SVG_CHARS) return null
      if (!svg.startsWith('<svg')) return null
      return {
        kind: 'snapshot',
        id: msg.id,
        svg,
        width,
        height,
        ...(errors ? { errors } : {}),
      }
    }

    return null
  }

  if (msg.kind === 'open') {
    if (typeof msg.url !== 'string') return null
    const rawUrl = msg.url.trim()
    if (!rawUrl || rawUrl.length > MAX_DEEP_LINK_CHARS) return null
    const parsed = parseDeepLink(rawUrl)
    if (!parsed) return null
    return { kind: 'open', url: parsed.path }
  }

  // `control` and any other intent kinds are strictly rejected from guest HTML.
  return null
}

/** Sliding-window rate limiter for guest-triggered Deck actions. */
export function createGuestActionRateLimiter(
  maxActions = GUEST_ACTION_MAX_PER_WINDOW,
  windowMs = GUEST_ACTION_WINDOW_MS,
) {
  const timestamps: number[] = []
  return {
    allow(now = Date.now()): boolean {
      const cutoff = now - windowMs
      while (timestamps.length > 0 && timestamps[0]! <= cutoff) {
        timestamps.shift()
      }
      if (timestamps.length >= maxActions) return false
      timestamps.push(now)
      return true
    },
    reset(): void {
      timestamps.length = 0
    },
  }
}

export type DeckHtmlMessageContext = {
  expectedSource: unknown
  expectedNonce: string
  /** True when the iframe currently owns document focus (`document.activeElement === iframe`). */
  focused: boolean
  /** True ONLY when `navigator.userActivation?.isActive === true`. */
  userActivationActive: boolean
  /** True when viewing a pinned historical snapshot (blocks all guest actions). */
  pinned?: boolean
  /** False when embedded in a non-interactive card preview (blocks all guest actions). */
  interactive?: boolean
  /** True when rendered in compact/embedded card layout (tighter height clamp). */
  compact?: boolean
  /** Optional explicit section height cap in px (80–2000). */
  maxHeight?: number | null
  /** Optional rate-limit predicate; returns true to permit the action. */
  allowAction?: () => boolean
  onReady: () => void
  onResize?: (height: number) => void
  onError?: (err: { message: string; line?: number; source?: string }) => void
  onAction?: (action: string, args: Record<string, unknown>, requestId?: string) => void
  /** Notified when an otherwise authenticated action intent with `requestId` is denied by host guards. */
  onActionDenied?: (requestId: string, reason: string) => void
  /** Notified when the guest invokes `window.theuthDeck.open(route)` or clicks an in-app deep link. */
  onOpen?: (path: string) => void
  /** Notified when the iframe replies to a host-initiated `kind: "snapshot"` request. */
  onSnapshot?: (res: DeckHtmlSnapshotIntent) => void
}

/**
 * Pure host-side bridge dispatcher for Deck HTML iframes.
 * Enforces opaque origin (`'null'`), exact iframe `contentWindow` source, matching per-revision nonce,
 * bounded height-sync, error forwarding, and for `action` intents: non-pinned & interactive view,
 * trusted focus + active user activation, and rate-limiting.
 */
export function handleDeckHtmlMessage(
  ev: { source: unknown; origin?: unknown; data: unknown },
  ctx: DeckHtmlMessageContext,
): boolean {
  if (!ctx.expectedSource || ev.source !== ctx.expectedSource) return false
  // Sandboxed iframes without `allow-same-origin` (both `theuth-page` and `srcDoc`) always have opaque `'null'` origin.
  if (ev.origin !== 'null') return false
  const intent = parseDeckGuestIntent(ev.data, ctx.expectedNonce)
  if (!intent) return false

  if (intent.kind === 'ready') {
    ctx.onReady()
    return true
  }

  if (intent.kind === 'height') {
    const clamped = clampDeckHtmlHeight(intent.px, ctx.compact, ctx.maxHeight)
    if (clamped === null) return false
    ctx.onResize?.(clamped)
    return true
  }

  if (intent.kind === 'resize') {
    const clamped = clampDeckHtmlHeight(intent.height, ctx.compact, ctx.maxHeight)
    if (clamped === null) return false
    ctx.onResize?.(clamped)
    return true
  }

  if (intent.kind === 'error') {
    ctx.onError?.({ message: intent.message, line: intent.line, source: intent.source })
    return true
  }

  if (intent.kind === 'snapshot') {
    ctx.onSnapshot?.(intent)
    return true
  }

  if (intent.kind === 'open') {
    if (ctx.interactive === false) return false
    if (!ctx.onOpen) return false
    if (!ctx.focused || !ctx.userActivationActive) return false
    if (ctx.allowAction && !ctx.allowAction()) return false
    ctx.onOpen(intent.url)
    return true
  }

  if (intent.kind === 'action') {
    if (ctx.pinned) {
      if (intent.requestId) {
        ctx.onActionDenied?.(intent.requestId, 'Deck is pinned to a historical snapshot')
      }
      return false
    }
    if (ctx.interactive === false) {
      if (intent.requestId) {
        ctx.onActionDenied?.(intent.requestId, 'Deck section is not interactive')
      }
      return false
    }
    if (!ctx.onAction) {
      if (intent.requestId) {
        ctx.onActionDenied?.(intent.requestId, 'Deck actions are unavailable')
      }
      return false
    }
    if (!ctx.focused || !ctx.userActivationActive) {
      if (intent.requestId) {
        ctx.onActionDenied?.(intent.requestId, 'Action requires active focus and user gesture')
      }
      return false
    }
    if (ctx.allowAction && !ctx.allowAction()) {
      if (intent.requestId) {
        ctx.onActionDenied?.(intent.requestId, 'Action rate limit exceeded')
      }
      return false
    }
    ctx.onAction(intent.action, intent.args, intent.requestId)
    return true
  }

  return false
}

// ---------------------------------------------------------------------------
// Host-controlled HTML document assembly (real DOMParser + quote-aware fallback)
// ---------------------------------------------------------------------------

export function buildBridgeScriptSource(nonce: string): string {
  const safeNonce = serializeSafeJson(nonce)
  const safeChannel = serializeSafeJson(DECK_BRIDGE_CHANNEL)
  const safeSnapshotFn = captureFrameSnapshotInDom
    .toString()
    .replace(/<\/script/gi, '<\\/script')
    .replace(/<!--/g, '<\\!--')
  return `(function(){
  var NONCE = ${safeNonce};
  var CH = ${safeChannel};
  var captureFrameSnapshot = (${safeSnapshotFn});
  var listeners = [];
  var statusListeners = [];
  var themeListeners = [];
  var hasPayload = false;
  var lastPayload = null;
  var hasStatus = false;
  var lastStatus = { state: "stopped", last_frame_at: null, error: null };
  var currentTheme = "light";
  var hasTheme = false;
  var readySent = false;
  var reqSeq = 0;
  var pending = Object.create(null);
  var pendingCount = 0;
  var inFlightSnapshots = Object.create(null);
  var lastHeight = 0;
  var resizeQueued = false;
  var errorCount = 0;
  function reportError(message, line, source) {
    if (errorCount >= 20) return;
    errorCount += 1;
    try {
      if (!window.parent) return;
      var text = String(message || "Unknown error").slice(0, 1000);
      var msg = { channel: CH, nonce: NONCE, kind: "error", message: text, source: source || "error" };
      if (typeof line === "number" && line > 0) msg.line = line;
      window.parent.postMessage(msg, "*");
    } catch (_) {}
  }
  function applyThemeVars(vars) {
    if (!vars || typeof vars !== "object" || !document.documentElement) return;
    var rootStyle = document.documentElement.style;
    var keys = Object.keys(vars);
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (k.indexOf("--") === 0 && typeof vars[k] === "string") {
        try { rootStyle.setProperty(k, vars[k]); } catch (_) {}
      }
    }
  }
  function postHeightNow() {
    resizeQueued = false;
    try {
      if (!window.parent) return;
      var de = document.documentElement;
      var body = document.body;
      var h = Math.ceil(Math.max(de ? de.scrollHeight : 0, body ? body.scrollHeight : 0));
      if (h > 0 && h !== lastHeight) {
        lastHeight = h;
        window.parent.postMessage({ channel: CH, nonce: NONCE, kind: "height", px: h }, "*");
      }
    } catch (_) {}
  }
  function scheduleHeight() {
    if (resizeQueued) return;
    resizeQueued = true;
    var raf = typeof window.requestAnimationFrame === "function" ? window.requestAnimationFrame : function(fn){ return setTimeout(fn, 16); };
    raf(postHeightNow);
  }
  function sendReady() {
    if (readySent) return;
    readySent = true;
    try {
      if (window.parent) {
        window.parent.postMessage({ channel: CH, nonce: NONCE, kind: "ready" }, "*");
      }
    } catch (_) {}
    scheduleHeight();
    try {
      if (typeof ResizeObserver === "function") {
        var ro = new ResizeObserver(scheduleHeight);
        if (document.documentElement) ro.observe(document.documentElement);
        if (document.body) ro.observe(document.body);
      }
    } catch (_) {}
  }
  window.addEventListener("error", function(ev) {
    var msg = (ev && ev.message) || (ev && ev.error && ev.error.message) || "Script error";
    reportError(msg, ev && typeof ev.lineno === "number" ? ev.lineno : undefined, "error");
  });
  window.addEventListener("unhandledrejection", function(ev) {
    var reason = ev ? ev.reason : null;
    var msg = reason && typeof reason.message === "string" ? reason.message : String(reason || "Unhandled promise rejection");
    reportError(msg, undefined, "rejection");
  });
  try {
    if (typeof console !== "undefined" && typeof console.error === "function") {
      var origConsoleError = console.error.bind(console);
      console.error = function() {
        var parts = [];
        for (var i = 0; i < arguments.length; i++) {
          var arg = arguments[i];
          if (arg instanceof Error) parts.push(arg.message);
          else if (typeof arg === "string") parts.push(arg);
          else { try { parts.push(JSON.stringify(arg)); } catch (_) { parts.push(String(arg)); } }
        }
        reportError(parts.join(" "), undefined, "console");
        return origConsoleError.apply(console, arguments);
      };
    }
  } catch (_) {}
  function postOpen(url) {
    if (typeof url !== "string") return false;
    var trimmed = url.trim();
    if (!trimmed || !window.parent) return false;
    try {
      window.parent.postMessage({ channel: CH, nonce: NONCE, kind: "open", url: trimmed }, "*");
      return true;
    } catch (_) {
      return false;
    }
  }
  document.addEventListener("click", function(ev) {
    var target = ev.target;
    var el = target && target.closest ? target.closest("a, area") : null;
    if (!el) return;
    var href = (
      el.getAttribute("href") ||
      (el.getAttributeNS && el.getAttributeNS("http://www.w3.org/1999/xlink", "href")) ||
      el.getAttribute("xlink:href") ||
      ""
    ).trim();
    if (href && href.charAt(0) !== "#") {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (/^theuth:\\/\\//i.test(href) || (href.charAt(0) === "/" && href.charAt(1) !== "/")) {
        postOpen(href);
      }
    }
  }, true);
  document.addEventListener("submit", function(ev) {
    ev.preventDefault();
    ev.stopImmediatePropagation();
  }, true);
  window.addEventListener("message", function(ev) {
    if (!ev || ev.source !== window.parent) return;
    var d = ev.data;
    if (!d || d.channel !== CH || d.nonce !== NONCE) return;
    if (d.kind === "data") {
      hasPayload = true;
      lastPayload = d.payload;
      var snap = listeners.slice();
      for (var i = 0; i < snap.length; i++) {
        try { snap[i](d.payload); } catch (err) { reportError(err && err.message ? err.message : String(err), undefined, "error"); }
      }
      scheduleHeight();
      return;
    }
    if (d.kind === "status") {
      hasStatus = true;
      lastStatus = d.status || { state: "stopped", last_frame_at: null, error: null };
      var stSnap = statusListeners.slice();
      for (var s = 0; s < stSnap.length; s++) {
        try { stSnap[s](lastStatus); } catch (err) { reportError(err && err.message ? err.message : String(err), undefined, "error"); }
      }
      return;
    }
    if (d.kind === "theme_vars") {
      applyThemeVars(d.vars);
      return;
    }
    if (d.kind === "theme") {
      var mode = d.theme === "dark" ? "dark" : "light";
      currentTheme = mode;
      hasTheme = true;
      try {
        if (document.documentElement) {
          document.documentElement.dataset.theme = mode;
          document.documentElement.style.colorScheme = mode;
        }
      } catch (_) {}
      if (d.vars) applyThemeVars(d.vars);
      var tSnap = themeListeners.slice();
      for (var t = 0; t < tSnap.length; t++) {
        try { tSnap[t](mode); } catch (_) {}
      }
      return;
    }
    if (d.kind === "snapshot" && typeof d.id === "string" && d.id) {
      var snapId = d.id;
      if (inFlightSnapshots[snapId]) return;
      inFlightSnapshots[snapId] = true;
      var snapOpts = {
        width: typeof d.width === "number" ? d.width : undefined,
        scale: typeof d.scale === "number" ? d.scale : 1.5,
        background: typeof d.background === "string" ? d.background : undefined
      };
      Promise.resolve().then(function() {
        return captureFrameSnapshot(snapOpts);
      }).then(function(res) {
        delete inFlightSnapshots[snapId];
        if (!window.parent) return;
        var msg = { channel: CH, nonce: NONCE, kind: "snapshot", id: snapId };
        if (res && typeof res.error === "string" && res.error) {
          msg.error = res.error.slice(0, 1000);
        } else if (res && typeof res.png_base64 === "string" && res.png_base64) {
          msg.png_base64 = res.png_base64;
          msg.width = res.width;
          msg.height = res.height;
        } else if (res && typeof res.svg === "string" && res.svg) {
          msg.svg = res.svg;
          msg.width = res.width;
          msg.height = res.height;
        } else {
          msg.error = "empty snapshot result";
        }
        if (res && Array.isArray(res.errors) && res.errors.length > 0) {
          msg.errors = res.errors.slice(0, 10);
        }
        window.parent.postMessage(msg, "*");
      }, function(err) {
        delete inFlightSnapshots[snapId];
        if (!window.parent) return;
        var errText = err && typeof err.message === "string" ? err.message : String(err || "snapshot failed");
        window.parent.postMessage({
          channel: CH,
          nonce: NONCE,
          kind: "snapshot",
          id: snapId,
          error: errText.slice(0, 1000)
        }, "*");
      });
      return;
    }
    if (d.kind === "action_result" && typeof d.requestId === "string") {
      var entry = pending[d.requestId];
      if (!entry) return;
      delete pending[d.requestId];
      pendingCount = Math.max(0, pendingCount - 1);
      clearTimeout(entry.timer);
      if (d.ok) {
        entry.resolve(d.result);
      } else {
        entry.reject(new Error(typeof d.error === "string" && d.error ? d.error : "Action failed"));
      }
    }
  });
  var api = {
    onData: function(cb) {
      if (typeof cb !== "function") return function() {};
      listeners.push(cb);
      if (hasPayload) {
        try { cb(lastPayload); } catch (err) { reportError(err && err.message ? err.message : String(err), undefined, "error"); }
      }
      return function() {
        var idx = listeners.indexOf(cb);
        if (idx !== -1) listeners.splice(idx, 1);
      };
    },
    onStatus: function(cb) {
      if (typeof cb !== "function") return function() {};
      statusListeners.push(cb);
      if (hasStatus) {
        try { cb(lastStatus); } catch (err) { reportError(err && err.message ? err.message : String(err), undefined, "error"); }
      }
      return function() {
        var idx = statusListeners.indexOf(cb);
        if (idx !== -1) statusListeners.splice(idx, 1);
      };
    },
    onTheme: function(cb) {
      if (typeof cb !== "function") return function() {};
      themeListeners.push(cb);
      if (hasTheme) { try { cb(currentTheme); } catch (_) {} }
      return function() {
        var idx = themeListeners.indexOf(cb);
        if (idx !== -1) themeListeners.splice(idx, 1);
      };
    },
    getTheme: function() {
      return currentTheme;
    },
    open: function(route) {
      return postOpen(route);
    },
    action: function(name, args) {
      if (typeof name !== "string" || !name) {
        return Promise.reject(new Error("Action name is required"));
      }
      if (!window.parent) {
        return Promise.reject(new Error("Host bridge unavailable"));
      }
      if (pendingCount >= 32) {
        return Promise.reject(new Error("Too many pending actions"));
      }
      var reqId = "html-" + NONCE.slice(0, 8) + "-" + (++reqSeq);
      return new Promise(function(resolve, reject) {
        var timer = setTimeout(function() {
          if (pending[reqId]) {
            delete pending[reqId];
            pendingCount = Math.max(0, pendingCount - 1);
            reject(new Error("Action timed out"));
          }
        }, 35000);
        pending[reqId] = { resolve: resolve, reject: reject, timer: timer };
        pendingCount += 1;
        try {
          window.parent.postMessage({
            channel: CH,
            nonce: NONCE,
            kind: "action",
            requestId: reqId,
            action: name,
            args: (args && typeof args === "object" && !Array.isArray(args)) ? args : {}
          }, "*");
        } catch (err) {
          delete pending[reqId];
          pendingCount = Math.max(0, pendingCount - 1);
          clearTimeout(timer);
          reject(err);
        }
      });
    }
  };
  Object.defineProperties(api, {
    data: { get: function() { return hasPayload ? lastPayload : null; }, enumerable: true },
    status: { get: function() { return lastStatus; }, enumerable: true }
  });
  Object.freeze(api);
  Object.defineProperty(window, "theuthDeck", { value: api, writable: false, configurable: false });
  if (document.readyState === "loading") {
    window.addEventListener("DOMContentLoaded", sendReady, { once: true });
  } else {
    sendReady();
  }
})();`
}

function stripDangerousDomNodes(root: ParentNode): void {
  const elements = Array.from(root.querySelectorAll('*'))
  for (const el of elements) {
    const tag = el.localName.toLowerCase()
    if (tag === 'base' || tag === 'noscript') {
      el.remove()
      continue
    }
    if (tag === 'meta' && el.hasAttribute('http-equiv')) {
      el.remove()
      continue
    }
    if (tag === 'template' && 'content' in el && (el as HTMLTemplateElement).content) {
      stripDangerousDomNodes((el as HTMLTemplateElement).content)
    }
  }
}

const ASCII_WS = new Set([' ', '\t', '\n', '\r', '\f'])
const LEADING_DOCTYPE_RE = /^<!doctype\s+html\s*>/i
const ATTR_NAME_RE = /^[a-zA-Z_:][a-zA-Z0-9_.:-]*/
const UNQUOTED_FORBIDDEN = new Set(['"', "'", '=', '<', '>', '`', '/'])

function isAsciiWs(ch: string | undefined): boolean {
  return ch !== undefined && ASCII_WS.has(ch)
}

function skipAsciiWs(input: string, pos: number): number {
  let i = pos
  while (i < input.length && isAsciiWs(input[i])) i++
  return i
}

function scanSafeLeadingStartTag(input: string, start: number, tagName: string): number | null {
  if (input[start] !== '<') return null
  const nameEnd = start + 1 + tagName.length
  if (input.slice(start + 1, nameEnd).toLowerCase() !== tagName) return null
  if (nameEnd >= input.length) return null
  const afterName = input[nameEnd]
  if (afterName === '>') return nameEnd + 1
  if (!isAsciiWs(afterName)) return null

  let i = nameEnd
  while (i < input.length) {
    i = skipAsciiWs(input, i)
    if (i >= input.length) return null
    const ch = input[i]
    if (ch === '>') return i + 1
    if (ch === '<' || ch === '/' || ch === '"' || ch === "'" || ch === '=') return null

    const nameMatch = ATTR_NAME_RE.exec(input.slice(i))
    if (!nameMatch) return null
    i += nameMatch[0].length
    i = skipAsciiWs(input, i)

    if (i < input.length && input[i] === '=') {
      i = skipAsciiWs(input, i + 1)
      if (i >= input.length) return null
      const valStart = input[i]
      if (valStart === '"' || valStart === "'") {
        const close = input.indexOf(valStart, i + 1)
        if (close === -1) return null
        i = close + 1
        if (i < input.length && !isAsciiWs(input[i]) && input[i] !== '>') return null
      } else {
        const startVal = i
        while (i < input.length && !isAsciiWs(input[i]) && input[i] !== '>') {
          const vch = input.charAt(i)
          if (UNQUOTED_FORBIDDEN.has(vch)) return null
          i++
        }
        if (i === startVal) return null
      }
    }
  }
  return null
}

function scanLeadingDocumentPrefix(input: string): { kind: 'head' | 'html'; end: number } | null {
  let pos = skipAsciiWs(input, 0)
  const doctypeMatch = LEADING_DOCTYPE_RE.exec(input.slice(pos))
  if (doctypeMatch) {
    pos = skipAsciiWs(input, pos + doctypeMatch[0].length)
  }

  const afterHtml = scanSafeLeadingStartTag(input, pos, 'html')
  if (afterHtml === null) return null

  const headStart = skipAsciiWs(input, afterHtml)
  if (/^<head(?:[\s/>]|$)/i.test(input.slice(headStart))) {
    const afterHead = scanSafeLeadingStartTag(input, headStart, 'head')
    if (afterHead === null) return null
    return { kind: 'head', end: afterHead }
  }

  return { kind: 'html', end: afterHtml }
}

function scanStartTag(
  input: string,
  attrStart: number,
): { end: number; hasHttpEquiv: boolean } {
  let i = attrStart
  let hasHttpEquiv = false
  const len = input.length

  while (i < len) {
    while (i < len && (isAsciiWs(input[i]) || input[i] === '/')) {
      if (input[i] === '/' && input[i + 1] === '>') {
        return { end: i + 2, hasHttpEquiv }
      }
      i++
    }
    if (i >= len) return { end: len, hasHttpEquiv }
    if (input[i] === '>') return { end: i + 1, hasHttpEquiv }

    const nameStart = i
    while (
      i < len &&
      !isAsciiWs(input[i]) &&
      input[i] !== '=' &&
      input[i] !== '/' &&
      input[i] !== '>'
    ) {
      i++
    }
    const attrName = input.slice(nameStart, i).toLowerCase()
    if (attrName === 'http-equiv') {
      hasHttpEquiv = true
    }

    i = skipAsciiWs(input, i)
    if (i < len && input[i] === '=') {
      i = skipAsciiWs(input, i + 1)
      if (i >= len) return { end: len, hasHttpEquiv }
      const ch = input[i]
      if (ch === '"' || ch === "'") {
        const close = input.indexOf(ch, i + 1)
        if (close === -1) return { end: len, hasHttpEquiv }
        i = close + 1
      } else {
        while (i < len && !isAsciiWs(input[i]) && input[i] !== '>') {
          i++
        }
      }
    } else if (i === nameStart) {
      i++
    }
  }
  return { end: len, hasHttpEquiv }
}

function findRawTextClose(input: string, from: number, tagName: string): number {
  const len = input.length
  let i = from
  while (i < len) {
    const lt = input.indexOf('</', i)
    if (lt === -1) return len
    const nameEnd = lt + 2 + tagName.length
    if (input.slice(lt + 2, nameEnd).toLowerCase() === tagName) {
      const next = input[nameEnd]
      if (next === '>' || next === '/' || isAsciiWs(next)) {
        const gt = input.indexOf('>', nameEnd)
        return gt === -1 ? len : gt + 1
      }
    }
    i = lt + 2
  }
  return len
}

function stripDangerousTagsOnce(html: string): string {
  const src = html.replace(/^\uFEFF/, '')
  const len = src.length
  let out = ''
  let lastEmit = 0
  let i = 0

  while (i < len) {
    const lt = src.indexOf('<', i)
    if (lt === -1) break

    if (src.startsWith('<!--', lt)) {
      if (src[lt + 4] === '>') {
        i = lt + 5
      } else if (src.startsWith('<!--->', lt)) {
        i = lt + 6
      } else {
        const closeStandard = src.indexOf('-->', lt + 4)
        const closeBang = src.indexOf('--!>', lt + 4)
        if (closeStandard === -1 && closeBang === -1) {
          i = len
        } else if (closeBang !== -1 && (closeStandard === -1 || closeBang < closeStandard)) {
          i = closeBang + 4
        } else {
          i = closeStandard + 3
        }
      }
      continue
    }

    const first = src[lt + 1]
    if (!first || !/[a-zA-Z]/.test(first)) {
      i = lt + 1
      continue
    }

    let nameEnd = lt + 2
    while (nameEnd < len && /[a-zA-Z0-9-]/.test(src.charAt(nameEnd))) nameEnd++
    const boundary = src[nameEnd]
    if (boundary !== undefined && !isAsciiWs(boundary) && boundary !== '/' && boundary !== '>') {
      i = nameEnd
      continue
    }

    const tagName = src.slice(lt + 1, nameEnd).toLowerCase()
    const scanned = scanStartTag(src, nameEnd)

    if (tagName === 'base' || (tagName === 'meta' && scanned.hasHttpEquiv)) {
      out += src.slice(lastEmit, lt)
      lastEmit = scanned.end
      i = scanned.end
      continue
    }

    if (tagName === 'noscript') {
      const closeEnd = findRawTextClose(src, scanned.end, 'noscript')
      out += src.slice(lastEmit, lt)
      lastEmit = closeEnd
      i = closeEnd
      continue
    }

    if (
      tagName === 'script' ||
      tagName === 'style' ||
      tagName === 'textarea' ||
      tagName === 'title' ||
      tagName === 'xmp'
    ) {
      i = findRawTextClose(src, scanned.end, tagName)
      continue
    }

    i = scanned.end
  }

  return lastEmit === 0 ? src : out + src.slice(lastEmit)
}

function stripDangerousTagsFallback(html: string): string {
  // Run to a bounded fixed point so deeply nested tag reconstruction like `<ba<base>se>` can never survive.
  let cur = html
  for (let pass = 0; pass < 64; pass++) {
    const next = stripDangerousTagsOnce(cur)
    if (next === cur) break
    cur = next
  }
  return cur
}

/**
 * Quote-balanced HTML5 scanner fallback (used only when `DOMParser` is unavailable, e.g. SSR).
 * Exported so unit tests can independently verify both the real `DOMParser` path and the fallback.
 */
export function buildDeckHtmlDocumentFallback(
  rawHtml: string,
  nonce: string,
  initialThemeVars?: Record<string, string> | null,
): string {
  if (typeof nonce !== 'string' || nonce.trim().length === 0) {
    throw new Error('Deck HTML nonce must be non-empty')
  }
  const sanitized = stripDangerousTagsFallback(rawHtml)
  const bridgeScript = buildBridgeScriptSource(nonce)
  const themeCss = buildDeckHtmlThemeCss(initialThemeVars)
  const headInject = [
    `<meta http-equiv="Content-Security-Policy" content="${DECK_HTML_CSP.replace(/"/g, '&quot;')}">`,
    '<meta charset="utf-8">',
    `<style data-theuth-deck-theme>${themeCss}</style>`,
    `<script>${bridgeScript}</script>`,
  ].join('\n')

  const leading = scanLeadingDocumentPrefix(sanitized)
  if (leading?.kind === 'head') {
    const prefix = sanitized.slice(0, leading.end)
    const rest = sanitized.slice(leading.end)
    return `${prefix}\n${headInject}\n${rest}`
  }
  if (leading?.kind === 'html') {
    const prefix = sanitized.slice(0, leading.end)
    const rest = sanitized.slice(leading.end)
    return `${prefix}\n<head>\n${headInject}\n</head>\n${rest}`
  }

  return `<!doctype html>\n<html>\n<head>\n${headInject}\n</head>\n<body>\n${sanitized}\n</body>\n</html>`
}

/**
 * Assemble a host-controlled, strict-CSP HTML document with the narrow `window.theuthDeck`
 * guest bridge and `:root` theme variables for a Deck HTML section.
 *
 * Uses the browser/webview's real HTML5 `DOMParser` when available to eliminate regex parsing
 * bypasses (comments, rawtext, quoted `>`, entity-encoded `http-equiv`, `<base>`, `<noscript>`
 * mXSS differentials, malformed leading tags, and `$`-pattern replacement hazards), placing the
 * host-controlled CSP `<meta>`, theme `<style>`, and bridge `<script>` as the very first children
 * of `<head>`. Falls back to the quote-balanced HTML5 scanner only in non-DOM environments.
 */
export function buildDeckHtmlDocument(
  rawHtml: string,
  nonce: string,
  initialThemeVars?: Record<string, string> | null,
): string {
  if (typeof nonce !== 'string' || nonce.trim().length === 0) {
    throw new Error('Deck HTML nonce must be non-empty')
  }
  const cleanSrc = rawHtml.replace(/^\uFEFF/, '')

  if (typeof DOMParser === 'undefined') {
    return buildDeckHtmlDocumentFallback(cleanSrc, nonce, initialThemeVars)
  }

  const doc = new DOMParser().parseFromString(cleanSrc, 'text/html')
  stripDangerousDomNodes(doc)

  const head = doc.head ?? doc.createElement('head')
  if (!doc.head && doc.documentElement) {
    doc.documentElement.insertBefore(head, doc.documentElement.firstChild)
  }

  const cspMeta = doc.createElement('meta')
  cspMeta.setAttribute('http-equiv', 'Content-Security-Policy')
  cspMeta.setAttribute('content', DECK_HTML_CSP)

  const charsetMeta = doc.createElement('meta')
  charsetMeta.setAttribute('charset', 'utf-8')

  const themeStyle = doc.createElement('style')
  themeStyle.setAttribute('data-theuth-deck-theme', '')
  themeStyle.textContent = buildDeckHtmlThemeCss(initialThemeVars)

  const bridgeScript = doc.createElement('script')
  bridgeScript.textContent = buildBridgeScriptSource(nonce)

  head.prepend(cspMeta, charsetMeta, themeStyle, bridgeScript)
  return `<!doctype html>\n${doc.documentElement.outerHTML}`
}

// Single canonical deep-link parser, route table, and `theuth://` formatter.
// Serves app `@OpenUrl`, Deck OpenUI `@OpenUrl`, Deck HTML `window.theuthDeck.open`,
// Deck Markdown links, `show_view` (`validateViewPath`), and Copy link actions.
import type { CrossSpaceTargetKind } from '@/lib/peek-store'

/** Longest accepted route / deep-link string (matches Rust `artifact::layout::MAX_PATH_CHARS`). */
export const MAX_DEEP_LINK_CHARS = 512

const CONTROL_OR_WS_RE = /[\s\u0000-\u001f\u007f]/
const SCHEME_PREFIX_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/
const THEUTH_SCHEME_RE = /^theuth:\/\//i
const TIME_LOCATOR_RE = /@((?:\d+:)?\d{1,2}:\d{2})$/
const SESSION_TURN_HASH_RE = /^#\d+$/

export const VALID_EXACT_PATHS: ReadonlySet<string> = new Set<string>([
  '/new',
  '/attention',
  '/activity',
  '/agents',
  '/agents/new',
  '/projects',
  '/tasks',
  '/tasks/graph',
  '/routines',
  '/routines/new',
  '/graphs',
  '/autoresearch',
  '/autoresearch/new',
  '/artifacts',
  '/knowledge',
  '/skills',
  '/notes',
  '/whiteboards',
  '/decks',
  '/terminals',
  '/notebooks',
  '/meetings',
  '/meetings/new',
  '/meetings/briefs',
  '/secrets',
  '/vault',
  '/vault/environments',
  '/costs',
  '/search',
  '/settings',
  '/library',
  '/tools',
])

export const VALID_PARAM_PATTERNS: readonly RegExp[] = [
  /^\/projects\/[^/]+$/,
  /^\/tasks\/[^/]+$/,
  /^\/notebooks\/[^/]+$/,
  /^\/notes\/[^/]+$/,
  /^\/agents\/[^/]+(?:\/[^/]+)?$/,
  /^\/routines\/[^/]+(?:\/[^/]+)?$/,
  /^\/graphs\/[^/]+$/,
  /^\/meetings\/[^/]+$/,
  /^\/autoresearch\/[^/]+$/,
  /^\/whiteboards\/[^/]+$/,
  /^\/decks\/[^/]+$/,
  /^\/terminals\/[^/]+$/,
  /^\/terminal\/[^/]+\/[^/]+$/,
  /^\/knowledge\/.+$/,
  /^\/artifacts\/[^/]+$/,
  /^\/attention\/[^/]+$/,
  /^\/skills\/[^/]+$/,
  /^\/sources\/[^/]+$/,
  /^\/vault\/environments\/[^/]+$/,
  /^\/settings\/environments\/[^/]+$/,
  /^\/settings\/[^/]+$/,
  /^\/tile\/plugin\/[^/]+$/,
]

const UNKNOWN_VIEW_HINT =
  'call pane_list() for available_views (e.g. /projects, /tasks, /notebooks, /notes, /knowledge, /agents, /routines, /meetings, /whiteboards, /decks, /artifacts, /autoresearch, /skills, /attention, /costs, /search, /settings/appearance, /c/<session_id>)'

const SESSION_ROUTE_RE = /^\/(?:c|sessions|session)\/([^/]+)$/

function safeDecode(seg: string): string {
  try {
    return decodeURIComponent(seg)
  } catch {
    return seg
  }
}

function timeLocatorToMs(timeStr: string): number {
  return timeStr.split(':').reduce((acc, part) => acc * 60 + Number(part), 0) * 1000
}

/**
 * If `raw` is a chat session route (`/c/<id>`, `/sessions/<id>`, or `/session/<id>`,
 * with optional trailing `/` and `?query`/`#hash`), return the decoded session id; else `null`.
 */
export function parseSessionViewPath(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed.startsWith('/')) return null
  const qIdx = trimmed.search(/[?#]/)
  const rawPathname = qIdx >= 0 ? trimmed.slice(0, qIdx) : trimmed
  const pathname = rawPathname.length > 1 && rawPathname.endsWith('/') ? rawPathname.slice(0, -1) : rawPathname
  const m = SESSION_ROUTE_RE.exec(pathname)
  if (!m?.[1]) return null
  return safeDecode(m[1])
}

/**
 * Validate a candidate view path against the app's known routes so agents never open a 404 pane.
 * Normalises chat session aliases (`/sessions/<id>`, `/session/<id>`) to canonical `/c/<id>`.
 */
export function validateViewPath(raw: string): { ok: true; normalized: string } | { ok: false; reason: string } {
  const trimmed = raw.trim()
  if (
    !trimmed ||
    trimmed.length > MAX_DEEP_LINK_CHARS ||
    !trimmed.startsWith('/') ||
    trimmed.startsWith('//') ||
    trimmed.includes('..') ||
    CONTROL_OR_WS_RE.test(trimmed) ||
    SCHEME_PREFIX_RE.test(trimmed)
  ) {
    return { ok: false, reason: `unknown view path '${raw}'; ${UNKNOWN_VIEW_HINT}` }
  }
  const qIdx = trimmed.search(/[?#]/)
  const rawPathname = qIdx >= 0 ? trimmed.slice(0, qIdx) : trimmed
  const suffix = qIdx >= 0 ? trimmed.slice(qIdx) : ''
  const pathname = rawPathname.length > 1 && rawPathname.endsWith('/') ? rawPathname.slice(0, -1) : rawPathname

  const sessionMatch = SESSION_ROUTE_RE.exec(pathname)
  if (sessionMatch?.[1]) {
    return { ok: true, normalized: `/c/${sessionMatch[1]}${suffix}` }
  }

  const matches = VALID_EXACT_PATHS.has(pathname) || VALID_PARAM_PATTERNS.some((re) => re.test(pathname))
  if (!matches) {
    return { ok: false, reason: `unknown view path '${raw}'; ${UNKNOWN_VIEW_HINT}` }
  }
  return { ok: true, normalized: `${pathname}${suffix}` }
}

export type ParsedDeepLink = {
  /** Canonical app route path starting with `/`, e.g. `/tasks/t-1`, `/c/s-1`, `/decks/d-1#sec-1`. */
  path: string
  /** Canonical `theuth://` URL, e.g. `theuth://tasks/t-1`, `theuth://c/s-1`, `theuth://decks/d-1#sec-1`. */
  theuthUrl: string
  /** Project-scoped target for cross-Space routing (`openAcrossLenses`), or `null` for harness-wide views. */
  crossSpace: { kind: CrossSpaceTargetKind; id: string } | null
}

/** Map a canonical app pathname to its cross-Space target entity, or `null` for harness-wide/list views. */
export function crossSpaceTargetForPath(path: string): { kind: CrossSpaceTargetKind; id: string } | null {
  const qIdx = path.search(/[?#]/)
  const rawPathname = qIdx >= 0 ? path.slice(0, qIdx) : path
  const pathname = rawPathname.length > 1 && rawPathname.endsWith('/') ? rawPathname.slice(0, -1) : rawPathname

  const session = SESSION_ROUTE_RE.exec(pathname)
  if (session?.[1]) return { kind: 'session', id: safeDecode(session[1]) }

  const parts = pathname.split('/').filter(Boolean)
  if (parts.length < 2) return null
  const [head, second] = parts
  if (!head || !second) return null

  if (head === 'knowledge') {
    return { kind: 'knowledge', id: parts.slice(1).map(safeDecode).join('/') }
  }
  if (parts.length !== 2) return null

  const id = safeDecode(second)
  switch (head) {
    case 'tasks':
      return id === 'graph' ? null : { kind: 'task', id }
    case 'notes':
      return { kind: 'note', id }
    case 'decks':
      return { kind: 'deck', id }
    case 'whiteboards':
      return { kind: 'whiteboard', id }
    case 'notebooks':
      return { kind: 'notebook', id }
    case 'sources':
      return { kind: 'source', id }
    case 'meetings':
      return id === 'new' || id === 'briefs' ? null : { kind: 'meeting', id }
    case 'artifacts':
      return { kind: 'artifact', id }
    case 'terminals':
      return { kind: 'terminal', id }
    default:
      return null
  }
}

/**
 * Split a `theuth://` body into `(pathname, query, hash)`, normalizing citation-order `#hash?query`
 * (e.g. `notes/n1#b12?s=0a1b2c3d`) into standard `(pathname, ?query, #hash)`.
 */
function splitTheuthBody(body: string): { pathname: string; query: string; hash: string } {
  const qIdx = body.indexOf('?')
  const hIdx = body.indexOf('#')
  if (qIdx < 0 && hIdx < 0) return { pathname: body, query: '', hash: '' }
  if (qIdx >= 0 && (hIdx < 0 || qIdx < hIdx)) {
    const pathname = body.slice(0, qIdx)
    const query = hIdx < 0 ? body.slice(qIdx) : body.slice(qIdx, hIdx)
    const hash = hIdx < 0 ? '' : body.slice(hIdx)
    return { pathname, query, hash }
  }
  // `#` appears before `?` (citation grammar: `theuth://notes/n1#b12?s=0a1b2c3d`)
  const pathname = body.slice(0, hIdx)
  if (qIdx < 0) return { pathname, query: '', hash: body.slice(hIdx) }
  const hash = body.slice(hIdx, qIdx)
  const query = body.slice(qIdx)
  return { pathname, query, hash }
}

/**
 * Parse either a `theuth://...` deep link or an app-relative `/...` route into a canonical `ParsedDeepLink`.
 * Returns `null` for `http(s):`, `javascript:`, `theuth://quit`, protocol-relative `//`, traversal `..`,
 * control/whitespace characters, or unknown routes.
 */
export function parseDeepLink(raw: unknown): ParsedDeepLink | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > MAX_DEEP_LINK_CHARS || CONTROL_OR_WS_RE.test(trimmed)) return null
  if (trimmed.includes('..')) return null

  if (THEUTH_SCHEME_RE.test(trimmed)) {
    const body = trimmed.slice('theuth://'.length)
    if (!body || body.startsWith('/')) return null

    const { pathname: rawPath, query: rawQuery, hash: rawHash } = splitTheuthBody(body)
    let pathname = rawPath.endsWith('/') && rawPath.length > 1 ? rawPath.slice(0, -1) : rawPath
    let query = rawQuery
    let hash = rawHash

    // `theuth://quit` is a shell lifecycle action, never a navigable view route.
    if (pathname === 'quit' || pathname.startsWith('quit/')) return null

    // `theuth://items/<id>` maps to `/tasks?view=items&q=<id>` (matches `citations.ts`).
    const itemMatch = /^items\/([^/]+)$/.exec(pathname)
    if (itemMatch?.[1]) {
      const id = safeDecode(itemMatch[1])
      return {
        path: `/tasks?view=items&q=${encodeURIComponent(id)}`,
        theuthUrl: `theuth://items/${encodePathSegment(id)}`,
        crossSpace: { kind: 'task', id },
      }
    }

    // Time locators `@mm:ss` / `@h:mm:ss` on `meetings/<id>` and `sources/<id>` ride in `#t<ms>`.
    if (!hash && (pathname.startsWith('meetings/') || pathname.startsWith('sources/'))) {
      const tm = TIME_LOCATOR_RE.exec(pathname)
      if (tm?.[1]) {
        pathname = pathname.slice(0, tm.index)
        hash = `#t${timeLocatorToMs(tm[1])}`
      }
    }

    // Session turn citation `#<digits>` is dropped (`/c/$session` has no `#turn`), matching `citations.ts`.
    if (/^(?:c|sessions|session)\/[^/]+$/.test(pathname) && SESSION_TURN_HASH_RE.test(hash)) {
      hash = ''
    }

    // Citation checksum query `?s=<sha8>` is dropped from the app route (kept only in raw citation hrefs).
    if (/^\?s=[0-9a-f]{8}$/.test(query)) {
      query = ''
    }

    const candidate = `/${pathname}${query}${hash}`
    const checked = validateViewPath(candidate)
    if (!checked.ok) return null
    return {
      path: checked.normalized,
      theuthUrl: `theuth://${checked.normalized.slice(1)}`,
      crossSpace: crossSpaceTargetForPath(checked.normalized),
    }
  }

  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return null
  const checked = validateViewPath(trimmed)
  if (!checked.ok) return null
  return {
    path: checked.normalized,
    theuthUrl: `theuth://${checked.normalized.slice(1)}`,
    crossSpace: crossSpaceTargetForPath(checked.normalized),
  }
}

/** True when `raw` is a valid `theuth://` deep link or canonical app-relative `/...` route. */
export function isDeepLink(raw: unknown): raw is string {
  return parseDeepLink(raw) !== null
}

/** Encode a single path/hash segment without mangling safe id chars. */
function encodePathSegment(id: string): string {
  return encodeURIComponent(id)
}

/** Attention IDs routinely contain colons (e.g. `ask:abc:1`, `env_access:ar-1`); keep `:` readable. */
function encodeAttentionSegment(id: string): string {
  return encodeURIComponent(id).replace(/%3A/gi, ':')
}

/** Format any valid app route or `theuth://` URL into its canonical `theuth://` deep link. */
export function formatDeepLink(route: string): string | null {
  return parseDeepLink(route)?.theuthUrl ?? null
}

/** Canonical `theuth://tasks/<id>` deep link for a task. */
export function taskDeepLink(id: string): string {
  return `theuth://tasks/${encodePathSegment(id)}`
}

/** Canonical `theuth://notes/<id>[#<block>]` deep link for a note or note block. */
export function noteDeepLink(id: string, block?: string | null): string {
  const base = `theuth://notes/${encodePathSegment(id)}`
  const b = block?.trim()
  return b ? `${base}#${encodePathSegment(b)}` : base
}

/** Canonical `theuth://decks/<deckId>[#<sectionId>]` deep link for a Deck or Deck section. */
export function deckDeepLink(deckId: string, sectionId?: string | null): string {
  const base = `theuth://decks/${encodePathSegment(deckId)}`
  const s = sectionId?.trim()
  return s ? `${base}#${encodePathSegment(s)}` : base
}

/** Canonical `theuth://attention/<id>` deep link for an attention item. */
export function attentionDeepLink(id: string): string {
  return `theuth://attention/${encodeAttentionSegment(id)}`
}

/** Canonical `theuth://c/<sessionId>` deep link for a chat session. */
export function sessionDeepLink(sessionId: string): string {
  return `theuth://c/${encodePathSegment(sessionId)}`
}

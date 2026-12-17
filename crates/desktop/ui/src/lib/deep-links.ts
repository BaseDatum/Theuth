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
  /^\/decks\/[^/]+\/editions\/\d+$/,
  /^\/decks\/[^/]+\/stories\/st-[A-Za-z0-9_-]+(?:@\d+)?$/,
  /^\/decks\/[^/]+\/items\/it-[A-Za-z0-9_-]+$/,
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
const ITEM_ROUTE_RE = /^\/items\/([^/]+)$/

function stripCitationChecksum(query: string): string {
  return /^\?s=[0-9a-f]{8}$/.test(query) ? '' : query
}

/**
 * Build canonical `/tasks?view=items&item=<id>[&...]` route for an item deep link,
 * preserving any caller query parameters (such as `project`, filters, or unknown params).
 */
function buildItemRoute(id: string, rawQuery: string, rawHash = ''): { path: string; theuthUrl: string } {
  const cleanedQuery = stripCitationChecksum(rawQuery)
  const extra = new URLSearchParams(cleanedQuery.startsWith('?') ? cleanedQuery.slice(1) : cleanedQuery)
  const params = new URLSearchParams()
  const explicitView = extra.get('view')
  params.set('view', explicitView && explicitView.trim() !== '' ? explicitView : 'items')
  params.set('item', id)
  for (const [k, v] of extra.entries()) {
    if (k === 'view' || k === 'item') continue
    params.append(k, v)
  }
  return {
    path: `/tasks?${params.toString()}${rawHash}`,
    theuthUrl: `theuth://items/${encodePathSegment(id)}${cleanedQuery}${rawHash}`,
  }
}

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

  const itemMatch = ITEM_ROUTE_RE.exec(pathname)
  if (itemMatch?.[1]) {
    const id = safeDecode(itemMatch[1])
    const hashIdx = suffix.indexOf('#')
    const rawQuery = hashIdx >= 0 ? suffix.slice(0, hashIdx) : suffix
    const rawHash = hashIdx >= 0 ? suffix.slice(hashIdx) : ''
    return { ok: true, normalized: buildItemRoute(id, rawQuery, rawHash).path }
  }

  const matches = VALID_EXACT_PATHS.has(pathname) || VALID_PARAM_PATTERNS.some((re) => re.test(pathname))
  if (!matches) {
    return { ok: false, reason: `unknown view path '${raw}'; ${UNKNOWN_VIEW_HINT}` }
  }
  return { ok: true, normalized: `${pathname}${suffix}` }
}

/** 249 §9.3: front-page sub-path anchor under `/decks/<deck>/(editions|stories|items)/…`. */
export type DeckAnchor =
  | { type: 'edition'; id: string; edition: number }
  | { type: 'story'; id: string; edition: number | null }
  | { type: 'item'; id: string; edition: null }

export type ParsedDeepLink = {
  /** Canonical app route path starting with `/`, e.g. `/tasks/t-1`, `/c/s-1`, `/decks/d-1#sec-1`. */
  path: string
  /** Canonical `theuth://` URL, e.g. `theuth://tasks/t-1`, `theuth://c/s-1`, `theuth://decks/d-1#sec-1`. */
  theuthUrl: string
  /** Project-scoped target for cross-Space routing (`openAcrossLenses`), or `null` for harness-wide views. */
  crossSpace: { kind: CrossSpaceTargetKind; id: string } | null
  /** Present for 249 §9.3 front-page sub-path links (`/decks/<deck>/(editions|stories|items)/…`). */
  anchor?: DeckAnchor
}

const FRONTPAGE_EDITION_RE = /^\d+$/
const FRONTPAGE_STORY_RE = /^(st-[A-Za-z0-9_-]+)(?:@(\d+))?$/
const FRONTPAGE_ITEM_RE = /^(it-[A-Za-z0-9_-]+)$/

/** Parse the front-page sub-path segments `['editions'|'stories'|'items', target]` into a `DeckAnchor`, or `null`. */
export function parseDeckSubpathAnchor(subKind: string, rawTarget: string): DeckAnchor | null {
  const target = safeDecode(rawTarget)
  if (subKind === 'editions') {
    if (!FRONTPAGE_EDITION_RE.test(target)) return null
    const edition = Number(target)
    if (!Number.isSafeInteger(edition) || edition < 1) return null
    return { type: 'edition', id: target, edition }
  }
  if (subKind === 'stories') {
    const m = FRONTPAGE_STORY_RE.exec(target)
    if (!m?.[1]) return null
    const edition = m[2] ? Number(m[2]) : null
    if (edition !== null && (!Number.isSafeInteger(edition) || edition < 1)) return null
    return { type: 'story', id: m[1], edition }
  }
  if (subKind === 'items') {
    const m = FRONTPAGE_ITEM_RE.exec(target)
    if (!m?.[1]) return null
    return { type: 'item', id: m[1], edition: null }
  }
  return null
}

/** Extract a 249 §9.3 `DeckAnchor` from a canonical app path like `/decks/<deck>/stories/st-…@41`, or `undefined`. */
export function deckAnchorForPath(path: string): DeckAnchor | undefined {
  const qIdx = path.search(/[?#]/)
  const rawPathname = qIdx >= 0 ? path.slice(0, qIdx) : path
  const pathname = rawPathname.length > 1 && rawPathname.endsWith('/') ? rawPathname.slice(0, -1) : rawPathname
  const parts = pathname.split('/').filter(Boolean)
  if (parts.length !== 4 || parts[0] !== 'decks' || !parts[1] || !parts[2] || !parts[3]) return undefined
  return parseDeckSubpathAnchor(parts[2], parts[3]) ?? undefined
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
  if (head === 'decks' && parts.length === 4 && parts[2] && parts[3] && parseDeckSubpathAnchor(parts[2], parts[3])) {
    return { kind: 'deck', id: safeDecode(second) }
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

    // `theuth://items/<id>[?project=...]` maps to `/tasks?view=items&item=<id>[&project=...]`.
    const itemMatch = /^items\/([^/]+)$/.exec(pathname)
    if (itemMatch?.[1]) {
      const id = safeDecode(itemMatch[1])
      const { path, theuthUrl } = buildItemRoute(id, query, hash)
      return {
        path,
        theuthUrl,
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
    const anchor = deckAnchorForPath(checked.normalized)
    return {
      path: checked.normalized,
      theuthUrl: `theuth://${checked.normalized.slice(1)}`,
      crossSpace: crossSpaceTargetForPath(checked.normalized),
      ...(anchor ? { anchor } : {}),
    }
  }

  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) return null
  const qIdx = trimmed.search(/[?#]/)
  const rawPathname = qIdx >= 0 ? trimmed.slice(0, qIdx) : trimmed
  const suffix = qIdx >= 0 ? trimmed.slice(qIdx) : ''
  const cleanPathname = rawPathname.length > 1 && rawPathname.endsWith('/') ? rawPathname.slice(0, -1) : rawPathname
  const relItemMatch = ITEM_ROUTE_RE.exec(cleanPathname)
  if (relItemMatch?.[1]) {
    const id = safeDecode(relItemMatch[1])
    const hashIdx = suffix.indexOf('#')
    const rawQuery = hashIdx >= 0 ? suffix.slice(0, hashIdx) : suffix
    const rawHash = hashIdx >= 0 ? suffix.slice(hashIdx) : ''
    const { path, theuthUrl } = buildItemRoute(id, rawQuery, rawHash)
    return {
      path,
      theuthUrl,
      crossSpace: { kind: 'task', id },
    }
  }
  const checked = validateViewPath(trimmed)
  if (!checked.ok) return null
  const anchor = deckAnchorForPath(checked.normalized)
  return {
    path: checked.normalized,
    theuthUrl: `theuth://${checked.normalized.slice(1)}`,
    crossSpace: crossSpaceTargetForPath(checked.normalized),
    ...(anchor ? { anchor } : {}),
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

/** Canonical `theuth://items/<id>` deep link for an item. */
export function itemDeepLink(id: string): string {
  return `theuth://items/${encodePathSegment(id)}`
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

/** 249 §9.3: parsed front-page link (`theuth://decks/<deck>/(editions|stories|items)/…` or `/decks/…`). */
export type ParsedFrontpageLink = {
  kind: 'deck'
  id: string
  /** The attachment id (`<deck>/(editions|stories|items)/…`, 249 §9.5). */
  attachId: string
  path: string
  theuthUrl: string
  anchor: DeckAnchor
}

/** Parse a single front-page link (`theuth://decks/…` or `/decks/…`) into its deck id, anchor, and attachment id. */
export function parseFrontpageLink(raw: unknown): ParsedFrontpageLink | null {
  const parsed = parseDeepLink(raw)
  if (!parsed?.anchor || parsed.crossSpace?.kind !== 'deck') return null
  const deckId = parsed.crossSpace.id
  const { anchor } = parsed
  const subPath =
    anchor.type === 'edition'
      ? `editions/${anchor.edition}`
      : anchor.type === 'story'
        ? `stories/${anchor.id}${anchor.edition != null ? `@${anchor.edition}` : ''}`
        : `items/${anchor.id}`
  return {
    kind: 'deck',
    id: deckId,
    attachId: `${deckId}/${subPath}`,
    path: parsed.path,
    theuthUrl: parsed.theuthUrl,
    anchor,
  }
}

/** Canonical `theuth://decks/<deck>/editions/<n>` deep link. */
export function frontpageEditionDeepLink(deckId: string, edition: number): string {
  return `theuth://decks/${encodePathSegment(deckId)}/editions/${Math.trunc(edition)}`
}

/** Canonical `theuth://decks/<deck>/stories/<st-id>[@<n>]` deep link. */
export function frontpageStoryDeepLink(deckId: string, storyId: string, edition?: number | null): string {
  const pin = edition != null && Number.isFinite(edition) ? `@${Math.trunc(edition)}` : ''
  return `theuth://decks/${encodePathSegment(deckId)}/stories/${encodePathSegment(storyId)}${pin}`
}

/** Canonical `theuth://decks/<deck>/items/<it-id>` deep link. */
export function frontpageItemDeepLink(deckId: string, itemId: string): string {
  return `theuth://decks/${encodePathSegment(deckId)}/items/${encodePathSegment(itemId)}`
}

/** Canonical `theuth://attention/<id>` deep link for an attention item. */
export function attentionDeepLink(id: string): string {
  return `theuth://attention/${encodeAttentionSegment(id)}`
}

/** Canonical `theuth://c/<sessionId>` deep link for a chat session. */
export function sessionDeepLink(sessionId: string): string {
  return `theuth://c/${encodePathSegment(sessionId)}`
}

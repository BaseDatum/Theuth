/**
 * Pure filtering, token parsing, suggestion, counting, and sorting logic for the unified Library view.
 *
 * Secrets (local vault and external connections) are intentionally excluded from every type list, token
 * parser, suggestion set, count, and filter — secrets keep their own dedicated `/secrets` screen.
 */

export const LIBRARY_TYPES = [
  'artifact',
  'knowledge',
  'skill',
  'note',
  'board',
  'whiteboard',
  'deck',
  'terminal',
  'notebook',
  'ask',
  'meeting',
  'brief',
] as const

export type LibraryItemType = (typeof LIBRARY_TYPES)[number]

export type LibrarySort = 'updated' | 'name' | 'type'

export type FilterToken =
  | { kind: 'type'; value: LibraryItemType }
  | { kind: 'project'; value: string }
  | { kind: 'updated'; value: string }

export type LibraryFilterState = {
  /** Structured filter tokens rendered as removable chips inside the omnibox. */
  tokens: readonly FilterToken[]
  /** Unparsed free-text query (matches item title, case-insensitive). */
  text: string
  /** Result ordering. Default: `'updated'` (newest-updated first). */
  sort: LibrarySort
}

export type LibraryItem = {
  /** Globally unique key across all types (e.g. `note:<id>`, `artifact:<call_id>`). */
  key: string
  /** Underlying item identifier. */
  id: string
  type: LibraryItemType
  title: string
  /** Small secondary type/sub-type label (e.g. `PDF`, `decision`, `local`, `live`, `node`). */
  subLabel?: string | null
  /** Compact metadata line (size, section count, duration, bullets preview, etc.). */
  meta?: string | null
  project: string | null
  /** Last updated / created timestamp in Unix ms (`0` when unknown, e.g. skills). */
  updatedMs: number
  /** Optional status tone for live/warn/error indicators. */
  statusTone?: 'live' | 'warn' | 'error' | null
  /** Optional status pill text. */
  statusLabel?: string | null
  /** Optional tags for display. */
  tags?: readonly string[]
  /** Optional type-specific metadata used by open/action handlers. */
  raw?: unknown
}

export type TypeDisplayMeta = {
  type: LibraryItemType
  /** Plural label used on type chips. */
  plural: string
  /** Singular label used on rows and suggestions. */
  singular: string
}

export const TYPE_META: Readonly<Record<LibraryItemType, TypeDisplayMeta>> = {
  artifact: { type: 'artifact', plural: 'Artifacts', singular: 'Artifact' },
  knowledge: { type: 'knowledge', plural: 'Knowledge', singular: 'Knowledge' },
  skill: { type: 'skill', plural: 'Skills', singular: 'Skill' },
  note: { type: 'note', plural: 'Notes', singular: 'Note' },
  board: { type: 'board', plural: 'Boards', singular: 'Board' },
  whiteboard: { type: 'whiteboard', plural: 'Whiteboards', singular: 'Whiteboard' },
  deck: { type: 'deck', plural: 'Decks', singular: 'Deck' },
  terminal: { type: 'terminal', plural: 'Terminals', singular: 'Terminal' },
  notebook: { type: 'notebook', plural: 'Notebooks', singular: 'Notebook' },
  ask: { type: 'ask', plural: 'Asks', singular: 'Ask' },
  meeting: { type: 'meeting', plural: 'Meetings', singular: 'Meeting' },
  brief: { type: 'brief', plural: 'Briefs', singular: 'Brief' },
}

const TYPE_INDEX: Readonly<Record<LibraryItemType, number>> = Object.fromEntries(
  LIBRARY_TYPES.map((t, i) => [t, i]),
) as Record<LibraryItemType, number>

/** Case-insensitive aliases accepted for `type:<t>` tokens. Never includes `secret` or `secrets`. */
const TYPE_ALIASES: Readonly<Record<string, LibraryItemType>> = {
  artifact: 'artifact',
  artifacts: 'artifact',
  knowledge: 'knowledge',
  skill: 'skill',
  skills: 'skill',
  note: 'note',
  notes: 'note',
  board: 'board',
  boards: 'board',
  whiteboard: 'whiteboard',
  whiteboards: 'whiteboard',
  wb: 'whiteboard',
  canvas: 'whiteboard',
  deck: 'deck',
  decks: 'deck',
  terminal: 'terminal',
  terminals: 'terminal',
  term: 'terminal',
  notebook: 'notebook',
  notebooks: 'notebook',
  nb: 'notebook',
  ask: 'ask',
  asks: 'ask',
  meeting: 'meeting',
  meetings: 'meeting',
  brief: 'brief',
  briefs: 'brief',
}

export const UPDATED_PRESETS = [
  { value: '24h', label: 'Last 24h' },
  { value: '7d', label: 'Last 7 days' },
  { value: '30d', label: 'Last 30 days' },
] as const

export const INITIAL_FILTER_STATE: LibraryFilterState = {
  tokens: [],
  text: '',
  sort: 'updated',
}

const HOUR_MS = 3_600_000
const DAY_MS = 86_400_000

/** Normalize a raw string to a canonical `LibraryItemType`, or `null` if unknown (including `secret`/`secrets`). */
export function normalizeLibraryType(raw: string): LibraryItemType | null {
  const key = raw.trim().toLowerCase()
  return TYPE_ALIASES[key] ?? null
}

/**
 * Parse an `updated:` token value (`today`, `24h`, `7d`, `30d`, `<N>h`, `<N>d`, `<N>w`) into a cutoff
 * timestamp in Unix ms (items with `updatedMs >= cutoff` match). Returns `null` for invalid values.
 */
export function parseUpdatedCutoff(raw: string, nowMs: number): number | null {
  const s = raw.trim().toLowerCase()
  if (!s) return null
  if (s === 'today') {
    const d = new Date(nowMs)
    return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  }
  const m = /^(\d+)([hdw])$/.exec(s)
  if (!m) return null
  const amount = Number(m[1])
  if (!Number.isFinite(amount) || amount <= 0) return null
  const unit = m[2]
  if (unit === 'h') return nowMs - amount * HOUR_MS
  if (unit === 'd') return nowMs - amount * DAY_MS
  if (unit === 'w') return nowMs - amount * 7 * DAY_MS
  return null
}

/** Normalize a valid `updated:` value, or return `null` if invalid. */
export function normalizeUpdatedValue(raw: string): string | null {
  const s = raw.trim().toLowerCase()
  if (s === 'today') return 'today'
  const m = /^(\d+)([hdw])$/.exec(s)
  if (!m) return null
  const amount = Number(m[1])
  if (!Number.isFinite(amount) || amount <= 0) return null
  return `${amount}${m[2]}`
}

/** Strip matching surrounding quotes from a token value (e.g. `"my project"` -> `my project`). */
function unquote(v: string): string {
  if (v.length >= 2 && ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'")))) {
    return v.slice(1, -1)
  }
  return v
}

/** Format a token back into its canonical text form. */
export function formatToken(token: FilterToken): string {
  const val = /\s/.test(token.value) ? `"${token.value}"` : token.value
  return `${token.kind}:${val}`
}

/**
 * Try to parse a single `key:value` segment into a `FilterToken`.
 * Returns `null` if the key is unrecognized or the value is invalid (e.g. `type:secret`).
 */
export function parseSingleToken(segment: string): FilterToken | null {
  const trimmed = segment.trim()
  const colon = trimmed.indexOf(':')
  if (colon <= 0) return null
  const key = trimmed.slice(0, colon).toLowerCase()
  const rawVal = unquote(trimmed.slice(colon + 1).trim())
  if (!rawVal) return null

  if (key === 'type') {
    const t = normalizeLibraryType(rawVal)
    return t ? { kind: 'type', value: t } : null
  }
  if (key === 'project') {
    return { kind: 'project', value: rawVal }
  }
  if (key === 'updated') {
    const u = normalizeUpdatedValue(rawVal)
    return u ? { kind: 'updated', value: u } : null
  }
  return null
}

/**
 * Parse a full query string into extracted valid tokens plus remaining free text.
 * Supports quoted values like `project:"my app"`. Invalid tokens (e.g. `type:secret`) stay as plain text.
 */
export function parseQueryInput(input: string): { tokens: FilterToken[]; text: string } {
  const tokens: FilterToken[] = []
  const freeParts: string[] = []
  // Split on whitespace outside quotes.
  const regex = /(?:[^\s"']+|"[^"]*"|'[^']*')+/g
  let match: RegExpExecArray | null
  while ((match = regex.exec(input)) !== null) {
    const part = match[0]
    const tok = parseSingleToken(part)
    if (tok) tokens.push(tok)
    else freeParts.push(part)
  }
  return { tokens, text: freeParts.join(' ') }
}

/**
 * Extract any completed trailing token from live typing when the user hits Space (e.g. `"type:note "`).
 * Preserves any leading free text (e.g. `"budget type:note "` -> token `type:note`, remaining `"budget"`).
 */
export function extractCompletedTokenOnSpace(input: string): { token: FilterToken; remaining: string } | null {
  if (!/\s$/.test(input)) return null
  const trimmedEnd = input.trimEnd()
  if (!trimmedEnd) return null

  // Match last whitespace-delimited token (supporting quoted value like project:"my app").
  const m = /(?:^|\s)((?:type|project|updated):(?:"[^"]+"|'[^']+'|\S+))$/i.exec(trimmedEnd)
  if (!m?.[1]) return null
  const token = parseSingleToken(m[1])
  if (!token) return null
  const idx = trimmedEnd.length - m[1].length
  const remaining = trimmedEnd.slice(0, idx).trim()
  return { token, remaining }
}

/** Add or update a token in a token list. `project` and `updated` are single-valued; `type` is multi-valued without duplicates. */
export function upsertToken(tokens: readonly FilterToken[], next: FilterToken): FilterToken[] {
  if (next.kind === 'type') {
    if (tokens.some((t) => t.kind === 'type' && t.value === next.value)) return [...tokens]
    return [...tokens, next]
  }
  if (next.kind === 'project') {
    const filtered = tokens.filter((t) => t.kind !== 'project')
    return [...filtered, next]
  }
  const filtered = tokens.filter((t) => t.kind !== 'updated')
  return [...filtered, next]
}

/** Toggle a `type:` token on/off (used by type chips and suggestion clicks). */
export function toggleTypeToken(tokens: readonly FilterToken[], type: LibraryItemType): FilterToken[] {
  const exists = tokens.some((t) => t.kind === 'type' && t.value === type)
  if (exists) return tokens.filter((t) => !(t.kind === 'type' && t.value === type))
  return [...tokens, { kind: 'type', value: type }]
}

/** Clear all `type:` tokens (clicking the "All" chip). */
export function clearTypeTokens(tokens: readonly FilterToken[]): FilterToken[] {
  return tokens.filter((t) => t.kind !== 'type')
}

/** Set or clear the single `project:` token (kept in sync with the Project select). */
export function setProjectToken(tokens: readonly FilterToken[], project: string | null): FilterToken[] {
  const filtered = tokens.filter((t) => t.kind !== 'project')
  if (!project || !project.trim()) return filtered
  return [...filtered, { kind: 'project', value: project.trim() }]
}

/** Set or clear the single `updated:` token (kept in sync with the Updated select). */
export function setUpdatedToken(tokens: readonly FilterToken[], updated: string | null): FilterToken[] {
  const filtered = tokens.filter((t) => t.kind !== 'updated')
  if (!updated) return filtered
  const norm = normalizeUpdatedValue(updated)
  if (!norm) return filtered
  return [...filtered, { kind: 'updated', value: norm }]
}

/** Remove token at `index`. */
export function removeTokenAt(tokens: readonly FilterToken[], index: number): FilterToken[] {
  if (index < 0 || index >= tokens.length) return [...tokens]
  return [...tokens.slice(0, index), ...tokens.slice(index + 1)]
}

/** Read derived filter values from `tokens` so chips, selects, and omnibox share one source of truth. */
export function readFilterValues(tokens: readonly FilterToken[]): {
  types: ReadonlySet<LibraryItemType>
  project: string | null
  updated: string | null
} {
  const types = new Set<LibraryItemType>()
  let project: string | null = null
  let updated: string | null = null
  for (const t of tokens) {
    if (t.kind === 'type') types.add(t.value)
    else if (t.kind === 'project') project = t.value
    else if (t.kind === 'updated') updated = t.value
  }
  return { types, project, updated }
}

/**
 * Filter items by all criteria EXCEPT `type:` tokens, so type chip counts remain informative
 * when toggling multiple type chips.
 * Free text matches `item.title` case-insensitively.
 */
export function filterBaseItems(
  items: readonly LibraryItem[],
  state: Pick<LibraryFilterState, 'tokens' | 'text'>,
  nowMs: number = Date.now(),
): LibraryItem[] {
  const { project, updated } = readFilterValues(state.tokens)
  const cutoff = updated ? parseUpdatedCutoff(updated, nowMs) : null
  const needle = state.text.trim().toLowerCase()
  const projLower = project ? project.toLowerCase() : null

  return items.filter((item) => {
    if (needle && !item.title.toLowerCase().includes(needle)) return false
    if (projLower !== null) {
      if (!item.project || item.project.toLowerCase() !== projLower) return false
    }
    if (cutoff !== null) {
      if (!item.updatedMs || item.updatedMs < cutoff) return false
    }
    return true
  })
}

/** Count items per `LibraryItemType` plus `all` total from the type-unfiltered base list. */
export function countByType(baseItems: readonly LibraryItem[]): {
  all: number
  byType: Record<LibraryItemType, number>
} {
  const byType = Object.fromEntries(LIBRARY_TYPES.map((t) => [t, 0])) as Record<LibraryItemType, number>
  for (const item of baseItems) {
    byType[item.type] = (byType[item.type] ?? 0) + 1
  }
  return { all: baseItems.length, byType }
}

/** Sort items according to `sort`: `'updated'` (newest first), `'name'` (A-Z), `'type'` (canonical type order, then newest). */
export function sortLibraryItems(items: readonly LibraryItem[], sort: LibrarySort): LibraryItem[] {
  const out = [...items]
  if (sort === 'name') {
    out.sort((a, b) => a.title.localeCompare(b.title, undefined, { sensitivity: 'base' }) || b.updatedMs - a.updatedMs)
  } else if (sort === 'type') {
    out.sort(
      (a, b) =>
        TYPE_INDEX[a.type] - TYPE_INDEX[b.type] ||
        b.updatedMs - a.updatedMs ||
        a.title.localeCompare(b.title, undefined, { sensitivity: 'base' }),
    )
  } else {
    out.sort((a, b) => b.updatedMs - a.updatedMs || a.title.localeCompare(b.title, undefined, { sensitivity: 'base' }))
  }
  return out
}

/** End-to-end pipeline: returns filtered & sorted items plus live chip counts. */
export function applyLibraryFilter(
  items: readonly LibraryItem[],
  state: LibraryFilterState,
  nowMs: number = Date.now(),
): {
  items: LibraryItem[]
  counts: { all: number; byType: Record<LibraryItemType, number> }
} {
  const base = filterBaseItems(items, state, nowMs)
  const counts = countByType(base)
  const { types } = readFilterValues(state.tokens)
  const matched = types.size === 0 ? base : base.filter((it) => types.has(it.type))
  return { items: sortLibraryItems(matched, state.sort), counts }
}

export type OmniboxSuggestion =
  | { kind: 'prefix'; key: 'type' | 'project' | 'updated'; label: string; insert: string; hint: string }
  | { kind: 'token'; token: FilterToken; label: string; description?: string; active: boolean }

/**
 * Compute autocomplete suggestions for the omnibox based on the current input text,
 * active tokens, available types, and known project names.
 */
export function getOmniboxSuggestions({
  input,
  tokens,
  availableTypes = LIBRARY_TYPES,
  projects = [],
}: {
  input: string
  tokens: readonly FilterToken[]
  availableTypes?: readonly LibraryItemType[]
  projects?: readonly string[]
}): OmniboxSuggestion[] {
  // Inspect the last whitespace-separated fragment the user is typing.
  const trimmedStart = input.trimStart()
  const lastSpace = trimmedStart.lastIndexOf(' ')
  const fragment = lastSpace >= 0 ? trimmedStart.slice(lastSpace + 1) : trimmedStart
  const lower = fragment.toLowerCase()
  const { types: activeTypes, project: activeProject, updated: activeUpdated } = readFilterValues(tokens)

  const colon = lower.indexOf(':')
  if (colon >= 0) {
    const key = lower.slice(0, colon)
    const valQuery = unquote(lower.slice(colon + 1))

    if (key === 'type') {
      const matched = availableTypes.filter(
        (t) => !valQuery || t.includes(valQuery) || TYPE_META[t].plural.toLowerCase().includes(valQuery),
      )
      if (valQuery) {
        matched.sort((a, b) => {
          const aPrefix = a.startsWith(valQuery) || TYPE_META[a].plural.toLowerCase().startsWith(valQuery) ? 0 : 1
          const bPrefix = b.startsWith(valQuery) || TYPE_META[b].plural.toLowerCase().startsWith(valQuery) ? 0 : 1
          return aPrefix - bPrefix
        })
      }
      return matched.map((t) => ({
        kind: 'token' as const,
        token: { kind: 'type' as const, value: t },
        label: `type:${t}`,
        description: TYPE_META[t].plural,
        active: activeTypes.has(t),
      }))
    }

    if (key === 'project') {
      const matched = projects.filter((p) => !valQuery || p.toLowerCase().includes(valQuery))
      if (valQuery) {
        matched.sort((a, b) => {
          const aPrefix = a.toLowerCase().startsWith(valQuery) ? 0 : 1
          const bPrefix = b.toLowerCase().startsWith(valQuery) ? 0 : 1
          return aPrefix - bPrefix
        })
      }
      return matched.map((p) => ({
        kind: 'token' as const,
        token: { kind: 'project' as const, value: p },
        label: formatToken({ kind: 'project', value: p }),
        description: 'Project',
        active: activeProject?.toLowerCase() === p.toLowerCase(),
      }))
    }

    if (key === 'updated') {
      const presets = [
        { value: 'today', desc: 'Updated today' },
        { value: '24h', desc: 'Last 24 hours' },
        { value: '7d', desc: 'Last 7 days' },
        { value: '30d', desc: 'Last 30 days' },
      ]
      const list = presets
        .filter((p) => !valQuery || p.value.includes(valQuery) || p.desc.toLowerCase().includes(valQuery))
        .map((p) => ({
          kind: 'token' as const,
          token: { kind: 'updated' as const, value: p.value },
          label: `updated:${p.value}`,
          description: p.desc,
          active: activeUpdated === p.value,
        }))
      // Also offer a custom typed duration if valid and not already in presets.
      const custom = normalizeUpdatedValue(valQuery)
      if (custom && !presets.some((p) => p.value === custom)) {
        list.unshift({
          kind: 'token' as const,
          token: { kind: 'updated' as const, value: custom },
          label: `updated:${custom}`,
          description: `Within ${custom}`,
          active: activeUpdated === custom,
        })
      }
      return list
    }

    return []
  }

  // No colon yet: if empty or matching a filter key prefix, suggest keys.
  const prefixes: Array<{ key: 'type' | 'project' | 'updated'; label: string; insert: string; hint: string }> = [
    { key: 'type', label: 'type:', insert: 'type:', hint: 'Filter by item type' },
    { key: 'project', label: 'project:', insert: 'project:', hint: 'Filter by project' },
    { key: 'updated', label: 'updated:', insert: 'updated:', hint: 'Filter by recency (24h, 7d, 30d, today)' },
  ]

  if (!lower) {
    return prefixes.map((p) => ({ kind: 'prefix', ...p }))
  }

  return prefixes
    .filter((p) => p.key.startsWith(lower))
    .map((p) => ({ kind: 'prefix', ...p }))
}

/** Replace the trailing fragment of `input` (after the last space) with `replacement`. */
export function replaceTrailingFragment(input: string, replacement: string): string {
  const lastSpace = input.lastIndexOf(' ')
  if (lastSpace < 0) return replacement
  return `${input.slice(0, lastSpace + 1)}${replacement}`
}

/** Remove the trailing fragment of `input` (after the last space), returning the remaining free text. */
export function stripTrailingFragment(input: string): string {
  const lastSpace = input.lastIndexOf(' ')
  if (lastSpace < 0) return ''
  return input.slice(0, lastSpace).trimEnd()
}

/** Compact relative time string (`just now`, `5m ago`, `2h ago`, `3d ago`, or `—` when unknown). */
export function formatRelativeUpdated(ms: number, nowMs: number = Date.now()): string {
  if (!ms || !Number.isFinite(ms)) return '—'
  const diff = Math.max(0, nowMs - ms)
  if (diff < 60_000) return 'just now'
  const mins = Math.floor(diff / 60_000)
  if (mins < 60) return `${mins}m ago`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours}h ago`
  const days = Math.floor(hours / 24)
  if (days < 30) return `${days}d ago`
  const months = Math.floor(days / 30)
  if (months < 12) return `${months}mo ago`
  const years = Math.floor(days / 365)
  return `${years}y ago`
}

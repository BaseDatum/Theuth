/**
 * Pure filtering, token parsing, suggestion, counting, and sorting logic for the unified Library view.
 *
 * Every known type, alias, icon, tint, and sub-type is derived from `librarySources` via
 * `deriveLibraryRegistry(sources)` rather than hard-coded here, so adding a source to `librarySources`
 * automatically wires up its chip, count, `type:` / `sub:` tokens, and omnibox suggestions.
 *
 * Secrets (local vault and external connections) are intentionally excluded from every type list, token
 * parser, suggestion set, count, and filter — secrets keep their own dedicated `/secrets` screen.
 */

import type { LibraryReturnSearch } from './origin'
import type { LucideIcon } from 'lucide-react'
import {
  type LibraryRow,
  type LibrarySource,
  type LibrarySubType,
  librarySources,
} from './librarySources'

/** Canonical type identifier derived from registered `LibrarySource` entries. */
export type LibraryItemType = string

/** Alias kept alongside `LibraryRow` for callers that refer to unified rows as library items. */
export type LibraryItem = LibraryRow

export type LibrarySort = 'updated' | 'name' | 'type'

export type FilterToken =
  | { kind: 'type'; value: LibraryItemType }
  | { kind: 'sub'; value: string }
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

/** Static metadata slice of a `LibrarySource` needed for registry derivation (no hooks required). */
export type LibrarySourceDescriptor = Pick<
  LibrarySource,
  'type' | 'label' | 'singular' | 'icon' | 'tint' | 'aliases' | 'subTypes'
>

export type TypeDisplayMeta = {
  type: LibraryItemType
  /** Plural label used on type chips. */
  plural: string
  /** Singular label used on rows and suggestions. */
  singular: string
  /** Icon component used on chips and row badges. */
  icon: LucideIcon
  /** Tailwind tint classes for row icon badges. */
  tint: string
  /** Merged sub-types declared by all sources contributing to this `type`. */
  subTypes: readonly LibrarySubType[]
}

export type LibraryRegistry = {
  /** Deduplicated canonical types in registration order (one chip per type). */
  types: readonly LibraryItemType[]
  /** Per-type display metadata, icon, tint, and merged sub-types. */
  metaByType: Readonly<Record<string, TypeDisplayMeta>>
  /** Canonical sort index per type. */
  typeIndex: Readonly<Record<string, number>>
  /** Case-insensitive alias -> canonical type lookup (never includes `secret`/`secrets`). */
  aliases: Readonly<Record<string, LibraryItemType>>
  /** Deduplicated sub-types across all registered sources. */
  subTypes: readonly LibrarySubType[]
  /** Normalized sub-type value -> descriptor lookup. */
  subTypeByValue: Readonly<Record<string, LibrarySubType>>
}

const DEFAULT_TYPE_TINT = 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]'

/** Explicitly rejected type names — secrets stay isolated on `/secrets`. */
const FORBIDDEN_TYPES: ReadonlySet<string> = new Set(['secret', 'secrets'])

/**
 * Derive all known types, merged metadata, aliases, and sub-types from a list of `LibrarySource`
 * descriptors.
 *
 * Multiple sources sharing the same `type` (for example live terminals + terminal history both
 * emitting `type: 'terminal'`) merge into a single type entry (one chip, combined counts) with
 * unioned `aliases` and `subTypes`. Any `secret`/`secrets` entry or alias is explicitly ignored.
 */
export function deriveLibraryRegistry(
  sources: readonly LibrarySourceDescriptor[] = librarySources,
): LibraryRegistry {
  const types: LibraryItemType[] = []
  const metaByType: Record<string, TypeDisplayMeta> = {}
  const mutableSubsByType = new Map<string, LibrarySubType[]>()
  const typeIndex: Record<string, number> = {}
  const aliases: Record<string, LibraryItemType> = {}
  const subTypes: LibrarySubType[] = []
  const subTypeByValue: Record<string, LibrarySubType> = {}

  const addAlias = (raw: string | undefined, canonical: LibraryItemType) => {
    if (!raw) return
    const key = raw.trim().toLowerCase()
    if (!key || FORBIDDEN_TYPES.has(key)) return
    if (!(key in aliases)) {
      aliases[key] = canonical
    }
  }

  for (const src of sources) {
    const canonical = src.type.trim().toLowerCase()
    if (!canonical || FORBIDDEN_TYPES.has(canonical)) continue

    if (!(canonical in metaByType)) {
      typeIndex[canonical] = types.length
      types.push(canonical)
      const typeSubs: LibrarySubType[] = []
      mutableSubsByType.set(canonical, typeSubs)
      metaByType[canonical] = {
        type: canonical,
        plural: src.label,
        singular: src.singular ?? src.label,
        icon: src.icon,
        tint: src.tint ?? DEFAULT_TYPE_TINT,
        subTypes: typeSubs,
      }
    }

    addAlias(canonical, canonical)
    addAlias(src.label, canonical)
    addAlias(src.singular, canonical)
    for (const alias of src.aliases ?? []) {
      addAlias(alias, canonical)
    }

    const typeSubs = mutableSubsByType.get(canonical)!
    for (const st of src.subTypes ?? []) {
      const val = st.value.trim().toLowerCase()
      if (!val || FORBIDDEN_TYPES.has(val)) continue
      const normalized: LibrarySubType = { value: val, label: st.label }
      if (!typeSubs.some((existing) => existing.value === val)) {
        typeSubs.push(normalized)
      }
      if (!(val in subTypeByValue)) {
        subTypeByValue[val] = normalized
        subTypes.push(normalized)
      }
    }
  }

  return {
    types,
    metaByType,
    typeIndex,
    aliases,
    subTypes,
    subTypeByValue,
  }
}

// Derived on first use, not at module init: `librarySources` is an imported const (release chunk order).
let defaultRegistryCache: LibraryRegistry | undefined
export const defaultLibraryRegistry = (): LibraryRegistry => (defaultRegistryCache ??= deriveLibraryRegistry(librarySources))

export const libraryTypes = (): readonly LibraryItemType[] => defaultLibraryRegistry().types

export const typeMeta = (): Readonly<Record<string, TypeDisplayMeta>> => defaultLibraryRegistry().metaByType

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

/** Hoisted case-insensitive collator — avoids constructing a new `Intl.Collator` per `.sort()` comparison. */
const TITLE_COLLATOR = new Intl.Collator(undefined, { sensitivity: 'base' })
const UPDATED_DURATION_RE = /^(\d+)([hdw])$/
const WHITESPACE_RE = /\s/
const TRAILING_WHITESPACE_RE = /\s$/
const TRAILING_TOKEN_RE = /(?:^|\s)((?:type|sub|project|updated):(?:"[^"]+"|'[^']+'|\S+))$/i

type RowSearchCache = {
  title: string
  titleLower: string
  project: string | undefined
  projectLower: string | null
  sub: string | undefined
  subLower: string | null
}

const rowSearchCache = new WeakMap<LibraryRow, RowSearchCache>()

function getRowSearchFields(item: LibraryRow): RowSearchCache {
  const cached = rowSearchCache.get(item)
  if (cached && cached.title === item.title && cached.project === item.project && cached.sub === item.sub) {
    return cached
  }
  const entry: RowSearchCache = {
    title: item.title,
    titleLower: item.title.toLowerCase(),
    project: item.project,
    projectLower: item.project ? item.project.toLowerCase() : null,
    sub: item.sub,
    subLower: item.sub ? item.sub.toLowerCase() : null,
  }
  rowSearchCache.set(item, entry)
  return entry
}

/** Normalize a raw string to a canonical `LibraryItemType`, or `null` if unknown (including `secret`/`secrets`). */
export function normalizeLibraryType(
  raw: string,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): LibraryItemType | null {
  const key = raw.trim().toLowerCase()
  if (!key || FORBIDDEN_TYPES.has(key)) return null
  return registry.aliases[key] ?? null
}

/** Normalize a raw `sub:` token value against registered source `subTypes`, or return `null` if unknown. */
export function normalizeLibrarySub(
  raw: string,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): string | null {
  const key = raw.trim().toLowerCase()
  if (!key || FORBIDDEN_TYPES.has(key)) return null
  if (key in registry.subTypeByValue) return key
  const byLabel = registry.subTypes.find((s) => s.label.toLowerCase() === key)
  return byLabel ? byLabel.value : null
}

/**
 * Parse an `updated:` token value (`today`, `24h`, `7d`, `30d`, `<N>h`, `<N>d`, `<N>w`) into a cutoff
 * timestamp in Unix ms (items with `updatedAt >= cutoff` match). Returns `null` for invalid values.
 */
export function parseUpdatedCutoff(raw: string, nowMs: number): number | null {
  const s = raw.trim().toLowerCase()
  if (!s) return null
  if (s === 'today') {
    const d = new Date(nowMs)
    return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  }
  const m = UPDATED_DURATION_RE.exec(s)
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
  const m = UPDATED_DURATION_RE.exec(s)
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
  const val = WHITESPACE_RE.test(token.value) ? `"${token.value}"` : token.value
  return `${token.kind}:${val}`
}

/**
 * Try to parse a single `key:value` segment into a `FilterToken`.
 * Returns `null` if the key is unrecognized or the value is invalid (e.g. `type:secret`).
 */
export function parseSingleToken(
  segment: string,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): FilterToken | null {
  const trimmed = segment.trim()
  const colon = trimmed.indexOf(':')
  if (colon <= 0) return null
  const key = trimmed.slice(0, colon).toLowerCase()
  const rawVal = unquote(trimmed.slice(colon + 1).trim())
  if (!rawVal) return null

  if (key === 'type') {
    const t = normalizeLibraryType(rawVal, registry)
    return t ? { kind: 'type', value: t } : null
  }
  if (key === 'sub') {
    const sub = normalizeLibrarySub(rawVal, registry)
    return sub ? { kind: 'sub', value: sub } : null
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
export function parseQueryInput(
  input: string,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): { tokens: FilterToken[]; text: string } {
  const tokens: FilterToken[] = []
  const freeParts: string[] = []
  // Split on whitespace outside quotes.
  const regex = /(?:[^\s"']+|"[^"]*"|'[^']*')+/g
  let match: RegExpExecArray | null
  while ((match = regex.exec(input)) !== null) {
    const part = match[0]
    const tok = parseSingleToken(part, registry)
    if (tok) tokens.push(tok)
    else freeParts.push(part)
  }
  return { tokens, text: freeParts.join(' ') }
}

/** The Library's filter as its `/library?q=&sort=` search (chips as `key:value` tokens, then free text); inverse of `filterFromSearch`. */
export function filterToSearch(filter: LibraryFilterState): LibraryReturnSearch {
  const q = [...filter.tokens.map(formatToken), filter.text.trim()].filter(Boolean).join(' ')
  return { ...(q ? { q } : {}), ...(filter.sort === 'name' || filter.sort === 'type' ? { sort: filter.sort } : {}) }
}

/**
 * Rebuild the filter a `/library?q=&sort=&type=` search describes; no search = `INITIAL_FILTER_STATE`. `type` (a canonical
 * type or alias) selects that type chip ahead of the chips in `q`, unless `q` already has it; an unknown `type` is ignored.
 */
export function filterFromSearch(search: LibraryReturnSearch, registry: LibraryRegistry = defaultLibraryRegistry()): LibraryFilterState {
  const { tokens, text } = parseQueryInput(search.q ?? '', registry)
  const type = search.type ? normalizeLibraryType(search.type, registry) : null
  const withType: FilterToken[] =
    type && !tokens.some((t) => t.kind === 'type' && t.value === type) ? [{ kind: 'type', value: type }, ...tokens] : tokens
  return { tokens: withType, text, sort: search.sort ?? INITIAL_FILTER_STATE.sort }
}

/**
 * Extract any completed trailing token from live typing when the user hits Space (e.g. `"type:note "`).
 * Preserves any leading free text (e.g. `"budget type:note "` -> token `type:note`, remaining `"budget"`).
 */
export function extractCompletedTokenOnSpace(
  input: string,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): { token: FilterToken; remaining: string } | null {
  if (!TRAILING_WHITESPACE_RE.test(input)) return null
  const trimmedEnd = input.trimEnd()
  if (!trimmedEnd) return null

  // Match last whitespace-delimited token (supporting quoted value like project:"my app").
  const m = TRAILING_TOKEN_RE.exec(trimmedEnd)
  if (!m?.[1]) return null
  const token = parseSingleToken(m[1], registry)
  if (!token) return null
  const idx = trimmedEnd.length - m[1].length
  const remaining = trimmedEnd.slice(0, idx).trim()
  return { token, remaining }
}

/** Add or update a token in a token list. `project` and `updated` are single-valued; `type` and `sub` are multi-valued without duplicates. */
export function upsertToken(tokens: readonly FilterToken[], next: FilterToken): FilterToken[] {
  if (next.kind === 'type' || next.kind === 'sub') {
    if (tokens.some((t) => t.kind === next.kind && t.value === next.value)) return [...tokens]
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

/** Toggle a `sub:` token on/off (used by sub-type chips and suggestion clicks). */
export function toggleSubToken(tokens: readonly FilterToken[], sub: string): FilterToken[] {
  const norm = sub.trim().toLowerCase()
  const exists = tokens.some((t) => t.kind === 'sub' && t.value === norm)
  if (exists) return tokens.filter((t) => !(t.kind === 'sub' && t.value === norm))
  return [...tokens, { kind: 'sub', value: norm }]
}

/** Clear all `type:` tokens (clicking the "All" chip). */
export function clearTypeTokens(tokens: readonly FilterToken[]): FilterToken[] {
  return tokens.filter((t) => t.kind !== 'type')
}

/** Clear all `sub:` tokens. */
export function clearSubTokens(tokens: readonly FilterToken[]): FilterToken[] {
  return tokens.filter((t) => t.kind !== 'sub')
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
  subs: ReadonlySet<string>
  project: string | null
  updated: string | null
} {
  const types = new Set<LibraryItemType>()
  const subs = new Set<string>()
  let project: string | null = null
  let updated: string | null = null
  for (const t of tokens) {
    if (t.kind === 'type') types.add(t.value)
    else if (t.kind === 'sub') subs.add(t.value)
    else if (t.kind === 'project') project = t.value
    else if (t.kind === 'updated') updated = t.value
  }
  return { types, subs, project, updated }
}

/**
 * Filter items by all criteria EXCEPT `type:` and `sub:` tokens, so type chip counts remain
 * informative when toggling multiple type chips.
 * Free text matches `item.title` case-insensitively.
 */
export function filterBaseItems(
  items: readonly LibraryRow[],
  state: Pick<LibraryFilterState, 'tokens' | 'text'>,
  nowMs: number = Date.now(),
): LibraryRow[] {
  const { project, updated } = readFilterValues(state.tokens)
  const cutoff = updated ? parseUpdatedCutoff(updated, nowMs) : null
  const needle = state.text.trim().toLowerCase()
  const projLower = project ? project.toLowerCase() : null

  if (!needle && projLower === null && cutoff === null) {
    return [...items]
  }

  const out: LibraryRow[] = []
  for (let i = 0; i < items.length; i++) {
    const item = items[i]!
    if (cutoff !== null && (!item.updatedAt || item.updatedAt < cutoff)) continue
    if (needle || projLower !== null) {
      const fields = getRowSearchFields(item)
      if (needle && !fields.titleLower.includes(needle)) continue
      if (projLower !== null && fields.projectLower !== projLower) continue
    }
    out.push(item)
  }
  return out
}

/** Count items per `LibraryItemType` plus `all` total from the type-unfiltered base list. */
export function countByType(
  baseItems: readonly LibraryRow[],
  registry: LibraryRegistry = defaultLibraryRegistry(),
): {
  all: number
  byType: Record<LibraryItemType, number>
} {
  const byType: Record<LibraryItemType, number> = {}
  for (const t of registry.types) byType[t] = 0
  for (let i = 0; i < baseItems.length; i++) {
    const t = baseItems[i]!.type
    byType[t] = (byType[t] ?? 0) + 1
  }
  return { all: baseItems.length, byType }
}

/** Count items per normalized `row.sub` value from the given list. */
export function countBySub(items: readonly LibraryRow[]): Record<string, number> {
  const bySub: Record<string, number> = {}
  for (let i = 0; i < items.length; i++) {
    const item = items[i]!
    if (!item.sub) continue
    const key = getRowSearchFields(item).subLower!
    bySub[key] = (bySub[key] ?? 0) + 1
  }
  return bySub
}

function sortLibraryItemsInPlace(
  out: LibraryRow[],
  sort: LibrarySort,
  registry: LibraryRegistry,
): LibraryRow[] {
  if (sort === 'name') {
    out.sort((a, b) => TITLE_COLLATOR.compare(a.title, b.title) || b.updatedAt - a.updatedAt)
  } else if (sort === 'type') {
    const typeIndex = registry.typeIndex
    out.sort(
      (a, b) =>
        (typeIndex[a.type] ?? Number.MAX_SAFE_INTEGER) - (typeIndex[b.type] ?? Number.MAX_SAFE_INTEGER) ||
        b.updatedAt - a.updatedAt ||
        TITLE_COLLATOR.compare(a.title, b.title),
    )
  } else {
    out.sort((a, b) => b.updatedAt - a.updatedAt || TITLE_COLLATOR.compare(a.title, b.title))
  }
  return out
}

/** Sort items according to `sort`: `'updated'` (newest first), `'name'` (A-Z), `'type'` (canonical type order, then newest). */
export function sortLibraryItems(
  items: readonly LibraryRow[],
  sort: LibrarySort,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): LibraryRow[] {
  return sortLibraryItemsInPlace([...items], sort, registry)
}

/** End-to-end pipeline: returns filtered & sorted items plus live chip and sub-type counts. */
export function applyLibraryFilter(
  items: readonly LibraryRow[],
  state: LibraryFilterState,
  nowMs: number = Date.now(),
  registry: LibraryRegistry = defaultLibraryRegistry(),
): {
  items: LibraryRow[]
  counts: { all: number; byType: Record<LibraryItemType, number>; bySub: Record<string, number> }
} {
  const { types, subs, project, updated } = readFilterValues(state.tokens)
  const cutoff = updated ? parseUpdatedCutoff(updated, nowMs) : null
  const needle = state.text.trim().toLowerCase()
  const projLower = project ? project.toLowerCase() : null
  const hasTypeFilter = types.size > 0
  const hasSubFilter = subs.size > 0

  const byType: Record<LibraryItemType, number> = {}
  for (const t of registry.types) byType[t] = 0
  const bySub: Record<string, number> = {}
  const matched: LibraryRow[] = []
  let all = 0

  for (let i = 0; i < items.length; i++) {
    const item = items[i]!
    if (cutoff !== null && (!item.updatedAt || item.updatedAt < cutoff)) continue
    let fields: RowSearchCache | undefined
    if (needle || projLower !== null) {
      fields = getRowSearchFields(item)
      if (needle && !fields.titleLower.includes(needle)) continue
      if (projLower !== null && fields.projectLower !== projLower) continue
    }

    all++
    byType[item.type] = (byType[item.type] ?? 0) + 1

    if (hasTypeFilter && !types.has(item.type)) continue

    if (item.sub) {
      const subLower = (fields ?? getRowSearchFields(item)).subLower!
      bySub[subLower] = (bySub[subLower] ?? 0) + 1
      if (hasSubFilter && !subs.has(subLower)) continue
    } else if (hasSubFilter) {
      continue
    }

    matched.push(item)
  }

  return {
    items: sortLibraryItemsInPlace(matched, state.sort, registry),
    counts: { all, byType, bySub },
  }
}

/** Collect merged sub-types for the given type list in registry order (deduplicated by `value`). */
export function getSubTypesForTypes(
  types: Iterable<LibraryItemType>,
  registry: LibraryRegistry = defaultLibraryRegistry(),
): LibrarySubType[] {
  const seen = new Set<string>()
  const out: LibrarySubType[] = []
  for (const t of types) {
    const meta = registry.metaByType[t]
    if (!meta) continue
    for (const st of meta.subTypes) {
      if (seen.has(st.value)) continue
      seen.add(st.value)
      out.push(st)
    }
  }
  return out
}

export type OmniboxSuggestion =
  | { kind: 'prefix'; key: 'type' | 'sub' | 'project' | 'updated'; label: string; insert: string; hint: string }
  | { kind: 'token'; token: FilterToken; label: string; description?: string; active: boolean }

/**
 * Compute autocomplete suggestions for the omnibox based on the current input text,
 * active tokens, available types, known project names, and the derived source registry.
 */
export function getOmniboxSuggestions({
  input,
  tokens,
  availableTypes,
  projects = [],
  registry = defaultLibraryRegistry(),
}: {
  input: string
  tokens: readonly FilterToken[]
  availableTypes?: readonly LibraryItemType[]
  projects?: readonly string[]
  registry?: LibraryRegistry
}): OmniboxSuggestion[] {
  const typesPool = availableTypes ?? registry.types
  // Inspect the last whitespace-separated fragment the user is typing.
  const trimmedStart = input.trimStart()
  const lastSpace = trimmedStart.lastIndexOf(' ')
  const fragment = lastSpace >= 0 ? trimmedStart.slice(lastSpace + 1) : trimmedStart
  const lower = fragment.toLowerCase()
  const {
    types: activeTypes,
    subs: activeSubs,
    project: activeProject,
    updated: activeUpdated,
  } = readFilterValues(tokens)

  const colon = lower.indexOf(':')
  if (colon >= 0) {
    const key = lower.slice(0, colon)
    const valQuery = unquote(lower.slice(colon + 1))

    if (key === 'type') {
      const matched = typesPool.filter((t) => {
        const plural = registry.metaByType[t]?.plural.toLowerCase() ?? t
        return !valQuery || t.includes(valQuery) || plural.includes(valQuery)
      })
      if (valQuery) {
        matched.sort((a, b) => {
          const aPlural = registry.metaByType[a]?.plural.toLowerCase() ?? a
          const bPlural = registry.metaByType[b]?.plural.toLowerCase() ?? b
          const aPrefix = a.startsWith(valQuery) || aPlural.startsWith(valQuery) ? 0 : 1
          const bPrefix = b.startsWith(valQuery) || bPlural.startsWith(valQuery) ? 0 : 1
          return aPrefix - bPrefix
        })
      }
      return matched.map((t) => ({
        kind: 'token' as const,
        token: { kind: 'type' as const, value: t },
        label: `type:${t}`,
        description: registry.metaByType[t]?.plural ?? t,
        active: activeTypes.has(t),
      }))
    }

    if (key === 'sub') {
      const relevantTypes = activeTypes.size > 0 ? [...activeTypes] : typesPool
      const subPool = getSubTypesForTypes(relevantTypes, registry)
      const matched = subPool.filter(
        (st) => !valQuery || st.value.includes(valQuery) || st.label.toLowerCase().includes(valQuery),
      )
      if (valQuery) {
        matched.sort((a, b) => {
          const aPrefix = a.value.startsWith(valQuery) || a.label.toLowerCase().startsWith(valQuery) ? 0 : 1
          const bPrefix = b.value.startsWith(valQuery) || b.label.toLowerCase().startsWith(valQuery) ? 0 : 1
          return aPrefix - bPrefix
        })
      }
      return matched.map((st) => ({
        kind: 'token' as const,
        token: { kind: 'sub' as const, value: st.value },
        label: `sub:${st.value}`,
        description: st.label,
        active: activeSubs.has(st.value),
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
  const basePrefixes: Array<{
    key: 'type' | 'sub' | 'project' | 'updated'
    label: string
    insert: string
    hint: string
  }> = [
    { key: 'type', label: 'type:', insert: 'type:', hint: 'Filter by item type' },
    { key: 'project', label: 'project:', insert: 'project:', hint: 'Filter by project' },
    { key: 'updated', label: 'updated:', insert: 'updated:', hint: 'Filter by recency (24h, 7d, 30d, today)' },
  ]

  const hasActiveTypeSubs = activeTypes.size > 0 && getSubTypesForTypes(activeTypes, registry).length > 0
  const hasAnySubs = getSubTypesForTypes(typesPool, registry).length > 0
  const subPrefix = { key: 'sub' as const, label: 'sub:', insert: 'sub:', hint: 'Filter by sub-type' }

  if (!lower) {
    const list = hasActiveTypeSubs ? [basePrefixes[0]!, subPrefix, basePrefixes[1]!, basePrefixes[2]!] : basePrefixes
    return list.map((p) => ({ kind: 'prefix', ...p }))
  }

  const candidates = hasAnySubs ? [basePrefixes[0]!, subPrefix, basePrefixes[1]!, basePrefixes[2]!] : basePrefixes
  return candidates.filter((p) => p.key.startsWith(lower)).map((p) => ({ kind: 'prefix', ...p }))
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

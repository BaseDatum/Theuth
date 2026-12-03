import { jsonrepair } from 'jsonrepair'
import type { BindStatus, DeckSection, ElementBindReport, SectionBindReport } from './types'

const FORBIDDEN_SEGMENTS = new Set(['__proto__', 'constructor', 'prototype'])
const PLACEHOLDER_RE = /\{\{([^}|]+?)(?:\|([^}]*))?\}\}/g

const ARRAY_ITEMS_COMPONENTS = new Set([
  'MetricGrid',
  'Bars',
  'Checklist',
  'KeyValueList',
  'Timeline',
  'Steps',
  'Tags',
  'LinkList',
  'FileList',
  'Tree',
  'Glossary',
  'Treemap',
  'Quadrant',
])

const SCALAR_TEXT_COMPONENTS = new Set([
  'Text',
  'Heading',
  'Badge',
  'Callout',
  'Code',
  'Quote',
])

const SCALAR_VALUE_COMPONENTS = new Set(['Metric', 'Gauge', 'Progress'])

function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (v === null || typeof v !== 'object' || Array.isArray(v)) return false
  const proto = Object.getPrototypeOf(v)
  return proto === Object.prototype || proto === null
}

function sanitizeJson(value: unknown, depth = 0, seen = new Set<object>()): unknown {
  if (depth > 16) return null
  if (value === null || typeof value === 'boolean' || typeof value === 'string') return value
  if (typeof value === 'number') return Number.isFinite(value) ? value : null
  if (typeof value !== 'object') return null
  if (seen.has(value)) return null
  seen.add(value)
  try {
    if (Array.isArray(value)) {
      return value.map((item) => sanitizeJson(item, depth + 1, seen))
    }
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(value as Record<string, unknown>)) {
      if (FORBIDDEN_SEGMENTS.has(key)) continue
      const v = (value as Record<string, unknown>)[key]
      if (v === undefined || typeof v === 'function' || typeof v === 'symbol') continue
      out[key] = sanitizeJson(v, depth + 1, seen)
    }
    return out
  } finally {
    seen.delete(value)
  }
}

/**
 * Resolve a dotted bind path (`kpis`, `raw.daily`, `rows.0.name`) against `frame`.
 * An empty or nullish path resolves to the whole `frame`.
 */
export function resolveBindPath(
  frame: unknown,
  path?: string | null,
): { hasFrame: boolean; found: boolean; value: unknown } {
  if (frame === null || frame === undefined) {
    return { hasFrame: false, found: false, value: undefined }
  }
  const trimmed = typeof path === 'string' ? path.trim() : ''
  if (!trimmed) {
    return { hasFrame: true, found: true, value: frame }
  }
  let cur: unknown = frame
  for (const part of trimmed.split('.')) {
    if (!part || FORBIDDEN_SEGMENTS.has(part)) {
      return { hasFrame: true, found: false, value: undefined }
    }
    if (cur === null || cur === undefined || typeof cur !== 'object') {
      return { hasFrame: true, found: false, value: undefined }
    }
    if (Array.isArray(cur)) {
      if (!/^\d+$/.test(part) || !Object.hasOwn(cur, part)) {
        return { hasFrame: true, found: false, value: undefined }
      }
      cur = cur[Number(part)]
    } else {
      if (!Object.hasOwn(cur, part)) {
        return { hasFrame: true, found: false, value: undefined }
      }
      cur = (cur as Record<string, unknown>)[part]
    }
  }
  return { hasFrame: true, found: cur !== undefined, value: cur }
}

/** True when `value` looks like a complete json-render spec (`{ root: string, elements: { ... } }`). */
export function isFullJsonRenderSpec(
  value: unknown,
): value is { root: string; elements: Record<string, unknown> } {
  if (!isPlainObject(value)) return false
  return typeof value.root === 'string' && value.root.length > 0 && isPlainObject(value.elements)
}

function looksLikeChartSeries(items: unknown[]): boolean {
  if (items.length === 0) return false
  return items.every(
    (item) =>
      isPlainObject(item) &&
      typeof item.name === 'string' &&
      Array.isArray(item.values) &&
      item.values.every((v) => typeof v === 'number' && Number.isFinite(v)),
  )
}

function normalizeTableRows(
  rawRows: unknown[],
  existingColumns: unknown,
): { rows: string[][]; columns?: string[] } {
  if (rawRows.length === 0) return { rows: [] }
  const first = rawRows[0]
  if (Array.isArray(first)) {
    const rows = rawRows.map((row) =>
      Array.isArray(row) ? row.map((cell) => (cell === null || cell === undefined ? '' : String(cell))) : [String(row ?? '')],
    )
    return { rows }
  }
  if (isPlainObject(first)) {
    const cols =
      Array.isArray(existingColumns) && existingColumns.length > 0 && existingColumns.every((c) => typeof c === 'string')
        ? (existingColumns as string[])
        : Object.keys(first)
    const rows = rawRows.map((item) => {
      if (!isPlainObject(item)) return cols.map(() => '')
      const keys = Object.keys(item)
      const lowerMap = new Map(keys.map((k) => [k.toLowerCase(), k]))
      return cols.map((col) => {
        const direct = Object.hasOwn(item, col) ? item[col] : item[lowerMap.get(col.toLowerCase()) ?? '']
        return direct === null || direct === undefined ? '' : String(direct)
      })
    })
    return Array.isArray(existingColumns) && existingColumns.length > 0 ? { rows } : { rows, columns: cols }
  }
  return { rows: rawRows.map((v) => [v === null || v === undefined ? '' : String(v)]) }
}

function normalizeMetricItems(items: unknown[]): unknown[] {
  return items.map((item) => {
    if (!isPlainObject(item)) return item
    if (typeof item.value === 'number' || typeof item.value === 'boolean') {
      return { ...item, value: String(item.value) }
    }
    return item
  })
}

function applyBoundValueToProps(
  type: string,
  authoredProps: Record<string, unknown>,
  rawVal: unknown,
): Record<string, unknown> {
  const value = sanitizeJson(rawVal)

  // 1. Object -> shallow-merge over props
  if (isPlainObject(value)) {
    const merged: Record<string, unknown> = { ...authoredProps, ...value }
    if (type === 'Metric' && (typeof merged.value === 'number' || typeof merged.value === 'boolean')) {
      merged.value = String(merged.value)
    }
    if (type === 'MetricGrid' && Array.isArray(merged.items)) {
      merged.items = normalizeMetricItems(merged.items)
    }
    if (type === 'Table' && Array.isArray(merged.rows)) {
      const normalized = normalizeTableRows(merged.rows, merged.columns)
      merged.rows = normalized.rows
      if (normalized.columns) merged.columns = normalized.columns
    }
    return merged
  }

  // 2. Array -> primary list prop per component
  if (Array.isArray(value)) {
    if (type === 'Table') {
      const normalized = normalizeTableRows(value, authoredProps.columns)
      return {
        ...authoredProps,
        ...(normalized.columns ? { columns: normalized.columns } : {}),
        rows: normalized.rows,
      }
    }
    if (type === 'BarChart' || type === 'LineChart') {
      if (looksLikeChartSeries(value)) {
        return { ...authoredProps, series: value }
      }
      const labels = value.map((item, idx) =>
        isPlainObject(item) && item.label !== undefined && item.label !== null
          ? String(item.label)
          : String(idx + 1),
      )
      const nums = value.map((item) => {
        if (isPlainObject(item)) {
          const n = Number(item.value ?? 0)
          return Number.isFinite(n) ? n : 0
        }
        const n = Number(item)
        return Number.isFinite(n) ? n : 0
      })
      const seriesName =
        typeof authoredProps.yLabel === 'string' && authoredProps.yLabel.trim()
          ? authoredProps.yLabel.trim()
          : typeof authoredProps.title === 'string' && authoredProps.title.trim()
            ? authoredProps.title.trim()
            : 'Value'
      return {
        ...authoredProps,
        labels,
        series: [{ name: seriesName, values: nums }],
      }
    }
    if (type === 'Sparkline') {
      const nums = value
        .map((v) => (typeof v === 'number' ? v : Number(v)))
        .filter((n) => Number.isFinite(n))
      return { ...authoredProps, values: nums }
    }
    if (type === 'MetricGrid') {
      return { ...authoredProps, items: normalizeMetricItems(value) }
    }
    if (ARRAY_ITEMS_COMPONENTS.has(type)) {
      return { ...authoredProps, items: value }
    }
    if (type === 'Calendar') return { ...authoredProps, days: value }
    if (type === 'Waterfall') return { ...authoredProps, steps: value }
    if (type === 'Funnel') return { ...authoredProps, stages: value }
    if (type === 'Gantt') return { ...authoredProps, tasks: value }
    if (type === 'ScatterChart') return { ...authoredProps, points: value }
    if (type === 'Kanban') return { ...authoredProps, columns: value }
    if (type === 'Loop') return { ...authoredProps, steps: value }
    if (type === 'Layers') return { ...authoredProps, layers: value }
    return { ...authoredProps, items: value }
  }

  // 3. Scalar -> `value` (Metric, Gauge, Progress) or `text` (Text/Heading/...)
  if (value !== null && value !== undefined) {
    if (type === 'Metric') {
      return { ...authoredProps, value: String(value) }
    }
    if (SCALAR_VALUE_COMPONENTS.has(type)) {
      const num = typeof value === 'number' ? value : Number(value)
      return { ...authoredProps, value: Number.isFinite(num) ? num : value }
    }
    if (SCALAR_TEXT_COMPONENTS.has(type)) {
      return { ...authoredProps, text: String(value) }
    }
    if (type === 'Alert') {
      return { ...authoredProps, message: String(value) }
    }
    return { ...authoredProps, value }
  }

  return authoredProps
}

function stripBindKeys(spec: Record<string, unknown>): Record<string, unknown> {
  if (!isPlainObject(spec.elements)) return spec
  const cleanElements: Record<string, unknown> = {}
  for (const [id, rawEl] of Object.entries(spec.elements)) {
    if (!isPlainObject(rawEl)) {
      cleanElements[id] = rawEl
      continue
    }
    const { bind: _ignored, ...rest } = rawEl
    cleanElements[id] = rest
  }
  return { ...spec, elements: cleanElements }
}

export type ApplyDeckBindingsResult = {
  /** Transformed spec with element-level `bind` resolved and stripped so the shared json-render validator accepts it. */
  spec: Record<string, unknown>
  /** Overall binding status for this json-render section. */
  status: BindStatus
  /** Per-element bind outcomes for elements that carried `"bind"`. */
  binds: ElementBindReport[]
  /** True when `data_key` resolved to a full json-render spec that replaced the authored spec. */
  replaced: boolean
  /** Human-readable explanation when status is missing_key/unsupported/no_frame. */
  detail?: string
}

/**
 * Pure binding transformer for Deck `json_render` sections (Shared Contract):
 * 1. Resolves `dataKey` against `frame` (empty `dataKey` selects the whole `frame`).
 * 2. If the value at `dataKey` is a full json-render spec (`{ root, elements }`), it REPLACES the authored spec.
 * 3. Otherwise walks authored `elements` and resolves each element's `"bind": "<path>"` against that slice:
 *    - object -> shallow-merge over `props`
 *    - array -> component's primary list prop (`items`, `rows`, `series` / `{labels, series}`, `values`, ...)
 *    - scalar -> `value` (Metric/Gauge/Progress) or `text` (Text/Heading/...)
 *    - missing path -> authored props kept, status `missing_key`
 * 4. Always strips `"bind"` keys from elements so the shared `JsonRenderFence` validator stays untouched.
 */
export function applyDeckBindings(
  spec: Record<string, unknown>,
  frame: unknown,
  dataKey?: string | null,
): ApplyDeckBindingsResult {
  const trimmedKey = typeof dataKey === 'string' && dataKey.trim() ? dataKey.trim() : null
  const sliceRes = resolveBindPath(frame, trimmedKey)

  // Full-spec replacement when data_key (or whole frame if authored spec has no elements) resolves to a full json-render spec.
  if (trimmedKey && sliceRes.found && isFullJsonRenderSpec(sliceRes.value)) {
    const clean = stripBindKeys(sanitizeJson(sliceRes.value) as Record<string, unknown>)
    return {
      spec: clean,
      status: 'bound',
      binds: [],
      replaced: true,
    }
  }

  // Also allow full-spec replacement when data_key is unset and the authored spec is empty/placeholder while frame is a full spec.
  if (!trimmedKey && sliceRes.found && isFullJsonRenderSpec(sliceRes.value) && !isPlainObject(spec.elements)) {
    const clean = stripBindKeys(sanitizeJson(sliceRes.value) as Record<string, unknown>)
    return {
      spec: clean,
      status: 'bound',
      binds: [],
      replaced: true,
    }
  }

  const rawElements = isPlainObject(spec.elements) ? spec.elements : {}
  const nextElements: Record<string, unknown> = {}
  const binds: ElementBindReport[] = []

  const sliceAvailable = sliceRes.hasFrame && sliceRes.found
  const sliceValue = sliceAvailable ? sliceRes.value : undefined

  for (const [id, rawEl] of Object.entries(rawElements)) {
    if (!isPlainObject(rawEl)) {
      nextElements[id] = rawEl
      continue
    }
    const { bind, ...rest } = rawEl
    if (typeof bind !== 'string') {
      nextElements[id] = rest
      continue
    }
    const bindPath = bind.trim()
    const elType = typeof rest.type === 'string' ? rest.type : ''
    const authoredProps = isPlainObject(rest.props) ? rest.props : {}

    if (!sliceRes.hasFrame) {
      binds.push({ element: id, path: bindPath, status: 'no_frame' })
      nextElements[id] = rest
      continue
    }
    if (!sliceRes.found) {
      binds.push({ element: id, path: bindPath, status: 'missing_key' })
      nextElements[id] = rest
      continue
    }

    const resolved = resolveBindPath(sliceValue, bindPath)
    if (!resolved.found || resolved.value === undefined) {
      binds.push({ element: id, path: bindPath, status: 'missing_key' })
      nextElements[id] = rest
      continue
    }

    const nextProps = applyBoundValueToProps(elType, authoredProps, resolved.value)
    binds.push({ element: id, path: bindPath, status: 'bound' })
    nextElements[id] = { ...rest, props: nextProps }
  }

  const outSpec: Record<string, unknown> = isPlainObject(spec.elements)
    ? { ...spec, elements: nextElements }
    : { ...spec }

  // Determine overall status
  const specText = JSON.stringify(spec)
  const hasPlaceholders = PLACEHOLDER_RE.test(specText)
  PLACEHOLDER_RE.lastIndex = 0

  if (binds.length > 0) {
    if (!sliceRes.hasFrame) {
      return {
        spec: outSpec,
        status: 'no_frame',
        binds,
        replaced: false,
        detail: 'Waiting for first live frame',
      }
    }
    if (trimmedKey && !sliceRes.found) {
      return {
        spec: outSpec,
        status: 'missing_key',
        binds,
        replaced: false,
        detail: `Key "${trimmedKey}" not found in frame`,
      }
    }
    const missing = binds.filter((b) => b.status === 'missing_key')
    if (missing.length > 0) {
      return {
        spec: outSpec,
        status: 'missing_key',
        binds,
        replaced: false,
        detail: `Missing bind path: ${missing.map((m) => m.path || '(root)').join(', ')}`,
      }
    }
    return { spec: outSpec, status: 'bound', binds, replaced: false }
  }

  if (trimmedKey) {
    if (!sliceRes.hasFrame) {
      return {
        spec: outSpec,
        status: 'no_frame',
        binds,
        replaced: false,
        detail: 'Waiting for first live frame',
      }
    }
    if (!sliceRes.found) {
      return {
        spec: outSpec,
        status: 'missing_key',
        binds,
        replaced: false,
        detail: `Key "${trimmedKey}" not found in frame`,
      }
    }
    if (hasPlaceholders) {
      return { spec: outSpec, status: 'bound', binds, replaced: false }
    }
    return {
      spec: outSpec,
      status: 'unsupported',
      binds,
      replaced: false,
      detail: `Key "${trimmedKey}" exists, but template has no element bind, placeholders, or full json-render spec`,
    }
  }

  if (hasPlaceholders) {
    if (!sliceRes.hasFrame) {
      return {
        spec: outSpec,
        status: 'no_frame',
        binds,
        replaced: false,
        detail: 'Waiting for first live frame',
      }
    }
    const paths = extractPlaceholderPaths(specText)
    const missing = paths.filter((p) => !resolveBindPath(frame, p).found)
    if (missing.length > 0) {
      return {
        spec: outSpec,
        status: 'missing_key',
        binds,
        replaced: false,
        detail: `Missing placeholder path: ${missing.join(', ')}`,
      }
    }
    return { spec: outSpec, status: 'bound', binds, replaced: false }
  }

  return { spec: outSpec, status: 'static', binds, replaced: false }
}

function extractPlaceholderPaths(text: string): string[] {
  const paths = new Set<string>()
  const re = new RegExp(PLACEHOLDER_RE.source, 'g')
  let m: RegExpExecArray | null
  while ((m = re.exec(text)) !== null) {
    const p = m[1]?.trim()
    if (p) paths.add(p)
  }
  return Array.from(paths)
}

function tryParseJsonObject(text: string): Record<string, unknown> | null {
  try {
    const parsed = JSON.parse(text)
    return isPlainObject(parsed) ? parsed : null
  } catch {
    try {
      const repaired = JSON.parse(jsonrepair(text))
      return isPlainObject(repaired) ? repaired : null
    } catch {
      return null
    }
  }
}

/**
 * Client-side fallback bind report computed with the exact same resolution rules as the backend,
 * used when `DeckDetail.bind_report` is absent or stale.
 */
export function computeSectionBindReport(
  section: DeckSection,
  frame: unknown,
  lastFrameAt?: string | null,
): SectionBindReport {
  const bind = section.data_key?.trim() || null
  const base = {
    section_id: section.id,
    title: section.title,
    kind: section.kind,
    bind,
    last_frame_at: lastFrameAt ?? null,
  }

  if (section.kind === 'json_render') {
    const parsed = tryParseJsonObject(section.content)
    if (!parsed) {
      const sliceRes = resolveBindPath(frame, bind)
      if (bind && sliceRes.found && isFullJsonRenderSpec(sliceRes.value)) {
        return { ...base, status: 'bound', binds: [] }
      }
      return {
        ...base,
        status: sliceRes.hasFrame ? 'unsupported' : 'no_frame',
        detail: 'Invalid json-render template',
        binds: [],
      }
    }
    const res = applyDeckBindings(parsed, frame, bind)
    return {
      ...base,
      status: res.status,
      detail: res.detail ?? null,
      binds: res.binds,
    }
  }

  if (section.kind === 'openui') {
    const usesDeckData =
      /\$deck_data\b/.test(section.content) ||
      /\$deck_status\b/.test(section.content) ||
      /Query\(\s*["']deck_data["']/.test(section.content) ||
      /Query\(\s*["']deck_status["']/.test(section.content)
    if (bind) {
      const res = resolveBindPath(frame, bind)
      if (!res.hasFrame) return { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
      if (!res.found) return { ...base, status: 'missing_key', detail: `Key "${bind}" not found in frame` }
      return { ...base, status: 'bound' }
    }
    if (!usesDeckData) {
      return { ...base, status: 'static' }
    }
    return frame === null || frame === undefined
      ? { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
      : { ...base, status: 'bound' }
  }

  if (section.kind === 'model_3d') {
    const placeholders = extractPlaceholderPaths(section.content)
    if (!bind && placeholders.length === 0) {
      return { ...base, status: 'static' }
    }
    const sliceRes = resolveBindPath(frame, bind)
    if (!sliceRes.hasFrame) {
      return { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
    }
    if (bind && !sliceRes.found) {
      return { ...base, status: 'missing_key', detail: `Key "${bind}" not found in frame` }
    }
    const target = bind ? sliceRes.value : frame
    if (placeholders.length > 0) {
      const missing = placeholders.filter((p) => {
        if (resolveBindPath(target, p).found) return false
        if (p.startsWith('data.') && target && typeof target === 'object' && !Array.isArray(target) && !Object.hasOwn(target, 'data')) {
          return !resolveBindPath(target, p.slice('data.'.length)).found
        }
        return true
      })
      if (missing.length > 0) {
        return {
          ...base,
          status: 'missing_key',
          detail: `Missing placeholder path: ${missing.join(', ')}`,
        }
      }
    }
    return { ...base, status: 'bound' }
  }

  if (section.kind === 'note') {
    const placeholders = extractPlaceholderPaths(section.content)
    if (bind) {
      const res = resolveBindPath(frame, bind)
      if (!res.hasFrame) return { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
      if (!res.found) return { ...base, status: 'missing_key', detail: `Key "${bind}" not found in frame` }
      if (placeholders.length > 0) {
        const missing = placeholders.filter((p) => !resolveBindPath(res.value, p).found)
        if (missing.length > 0) {
          return {
            ...base,
            status: 'missing_key',
            detail: `Missing placeholder path: ${missing.join(', ')}`,
          }
        }
      }
      return { ...base, status: 'bound' }
    }
    if (placeholders.length === 0) {
      return { ...base, status: 'static' }
    }
    if (frame === null || frame === undefined) {
      return { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
    }
    const missing = placeholders.filter((p) => !resolveBindPath(frame, p).found)
    if (missing.length > 0) {
      return {
        ...base,
        status: 'missing_key',
        detail: `Missing placeholder path: ${missing.join(', ')}`,
      }
    }
    return { ...base, status: 'bound' }
  }

  // html
  const usesBridge =
    /theuthDeck/.test(section.content) || /addEventListener\(\s*["']message["']/.test(section.content)
  if (bind) {
    const res = resolveBindPath(frame, bind)
    if (!res.hasFrame) return { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
    if (!res.found) return { ...base, status: 'missing_key', detail: `Key "${bind}" not found in frame` }
    return { ...base, status: 'bound' }
  }
  if (!usesBridge) {
    return { ...base, status: 'static' }
  }
  return frame === null || frame === undefined
    ? { ...base, status: 'no_frame', detail: 'Waiting for first live frame' }
    : { ...base, status: 'bound' }
}

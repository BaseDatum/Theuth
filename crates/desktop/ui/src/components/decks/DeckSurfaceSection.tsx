import { jsonrepair } from 'jsonrepair'
import { lazy, Suspense, useMemo, useState } from 'react'
import { parseScene3dJson, sceneSummaryLine } from '@/components/chat/Model3dFence'
import { BareSurface } from '@/components/chat/surface/bare'
import { DeckInteractContext, type DeckInteractContextValue } from '@/components/chat/surface/deck-context'
import { JsonRenderFence, type JsonRenderFenceProps } from '@/components/chat/surface/JsonRenderFence'
import { parseSpec } from '@/components/chat/surface/parse'
import { applyDeckBindings, isFullJsonRenderSpec, resolveBindPath } from './deck-bind'

const LazyScene3DView = lazy(() => import('@/components/model3d/Scene3DView'))

const FORBIDDEN_PATH_SEGMENTS = new Set(['__proto__', 'constructor', 'prototype'])
const PLACEHOLDER_RE = /\{\{([^}|]+?)(?:\|([^}]*))?\}\}/g
const EXACT_PLACEHOLDER_RE = /^\{\{([^}|]+?)(?:\|([^}]*))?\}\}$/
const MAX_STRUCTURED_DEPTH = 16

/** Look up a dotted own-property path like `metrics.arr` inside an arbitrary JSON value. */
export function lookupPath(data: unknown, path: string): unknown {
  if (data === null || data === undefined || !path) return undefined
  let cur: unknown = data
  for (const part of path.split('.')) {
    if (!part || FORBIDDEN_PATH_SEGMENTS.has(part)) return undefined
    if (cur === null || cur === undefined || typeof cur !== 'object') return undefined
    if (Array.isArray(cur)) {
      if (!/^\d+$/.test(part) || !Object.hasOwn(cur, part)) return undefined
      cur = cur[Number(part)]
    } else {
      if (!Object.hasOwn(cur, part)) return undefined
      cur = (cur as Record<string, unknown>)[part]
    }
  }
  return cur
}

function sanitizeStructuredValue(
  value: unknown,
  depth = 0,
  ancestors = new Set<object>(),
): unknown {
  if (depth > MAX_STRUCTURED_DEPTH) return null
  if (value === null || typeof value === 'boolean' || typeof value === 'string') return value
  if (typeof value === 'number') return Number.isFinite(value) ? value : null
  if (typeof value !== 'object') return null
  if (ancestors.has(value)) return null
  ancestors.add(value)
  try {
    if (Array.isArray(value)) {
      const out: unknown[] = []
      for (let i = 0; i < value.length; i++) {
        out.push(sanitizeStructuredValue(value[i], depth + 1, ancestors))
      }
      return out
    }
    const obj = value as Record<string, unknown>
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(obj)) {
      if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
      const v = obj[key]
      if (v === undefined || typeof v === 'function' || typeof v === 'symbol') continue
      out[key] = sanitizeStructuredValue(v, depth + 1, ancestors)
    }
    return out
  } finally {
    ancestors.delete(value)
  }
}

function formatPlaceholderValue(val: unknown, fallback?: string): string {
  if (val === undefined || val === null) return fallback ?? ''
  if (typeof val === 'string') return val
  if (typeof val === 'number' || typeof val === 'boolean') return String(val)
  try {
    const serialized = JSON.stringify(val)
    return serialized === undefined ? (fallback ?? '') : serialized
  } catch {
    return fallback ?? ''
  }
}

function interpolateString(input: string, data: unknown): string {
  return input.replace(PLACEHOLDER_RE, (_m, rawPath: string, fallback?: string) => {
    const val = lookupPath(data, rawPath.trim())
    return formatPlaceholderValue(val, fallback)
  })
}

function interpolateJsonAst(node: unknown, data: unknown): unknown {
  if (typeof node === 'string') {
    const exact = EXACT_PLACEHOLDER_RE.exec(node)
    if (exact) {
      const val = lookupPath(data, exact[1]!.trim())
      if (val !== undefined && val !== null) {
        return sanitizeStructuredValue(val)
      }
      return exact[2] ?? ''
    }
    return interpolateString(node, data)
  }
  if (Array.isArray(node)) {
    return node.map((item) => interpolateJsonAst(item, data))
  }
  if (node !== null && typeof node === 'object') {
    const obj = node as Record<string, unknown>
    const isActionButton = obj.type === 'ActionButton'
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(obj)) {
      if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
      const val = obj[key]
      if (isActionButton && key === 'props' && val !== null && typeof val === 'object' && !Array.isArray(val)) {
        out[key] = interpolateActionButtonProps(val as Record<string, unknown>, data)
      } else {
        out[key] = interpolateJsonAst(val, data)
      }
    }
    return out
  }
  return node
}

function interpolateActionButtonProps(
  props: Record<string, unknown>,
  data: unknown,
): Record<string, unknown> {
  const out: Record<string, unknown> = {}
  for (const key of Object.keys(props)) {
    if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
    const val = props[key]
    if (key === 'args_json' && typeof val === 'string') {
      // Parse `args_json` into its own JSON AST before interpolating placeholders so untrusted
      // live values can never break out of a string literal to inject arbitrary action parameters.
      if (!val.trim()) {
        out[key] = val
      } else {
        try {
          const parsedArgs = JSON.parse(val)
          out[key] = JSON.stringify(interpolateJsonAst(parsedArgs, data))
        } catch {
          // Do not raw-interpolate untrusted data into invalid JSON; leave uninterpolated so
          // ActionButton's parser rejects it safely instead of executing injected keys.
          out[key] = val
        }
      }
    } else {
      out[key] = interpolateJsonAst(val, data)
    }
  }
  return out
}

function tryParseObject(template: string): Record<string, unknown> | null {
  try {
    const parsed = JSON.parse(template)
    return parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null
  } catch {
    try {
      const repaired = JSON.parse(jsonrepair(template))
      return repaired !== null && typeof repaired === 'object' && !Array.isArray(repaired)
        ? (repaired as Record<string, unknown>)
        : null
    } catch {
      return null
    }
  }
}

/**
 * Resolve Deck `json_render` bindings AND interpolate `{{path|default}}` placeholders:
 * 1. If `dataKey` resolves to a full json-render spec (`{ root, elements }`), it replaces the authored spec.
 * 2. Otherwise applies element-level `"bind"` resolution via `applyDeckBindings(parsed, frame, dataKey)`
 *    (stripping `"bind"` keys so the shared renderer stays unchanged).
 * 3. Interpolates `{{path|default}}` placeholders against the selected slice (AST-safe, including `ActionButton.args_json`).
 */
export function interpolateDeckJsonTemplate(
  template: string,
  data: unknown,
  dataKey?: string | null,
): string {
  const trimmedKey = typeof dataKey === 'string' && dataKey.trim() ? dataKey.trim() : null
  const sliceRes = resolveBindPath(data, trimmedKey)
  const sliceData = sliceRes.found ? sliceRes.value : trimmedKey ? null : data

  // Full-spec replacement even when the authored template is empty or minimal.
  if (trimmedKey && sliceRes.found && isFullJsonRenderSpec(sliceRes.value)) {
    const bound = applyDeckBindings({}, data, trimmedKey)
    return JSON.stringify(bound.spec)
  }

  const parsed = tryParseObject(template)
  if (parsed) {
    const bound = applyDeckBindings(parsed, data, trimmedKey)
    return JSON.stringify(interpolateJsonAst(bound.spec, sliceData))
  }

  // Fallback for severely malformed/in-progress JSON templates: escape per-placeholder safely without crashing.
  return template.replace(PLACEHOLDER_RE, (_m, rawPath: string, fallback?: string) => {
    const val = lookupPath(sliceData, rawPath.trim())
    const text = formatPlaceholderValue(val, fallback)
    const encoded = JSON.stringify(text)
    return encoded === undefined ? '' : encoded.slice(1, -1)
  })
}

type Props = {
  sectionId?: string
  template: string
  /** Full section frame when `dataKey` is provided, or already-sliced data when `dataKey` is omitted. */
  data: unknown
  dataKey?: string | null
  context: DeckInteractContextValue
  bare?: boolean
}

/**
 * Renders a Deck's native `json-render` section with full-spec `data_key` replacement,
 * element-level `bind` resolution, and live snapshot/frame interpolation inside
 * `DeckInteractContext.Provider`. Validation errors render inline as a readable error card.
 */
export function DeckSurfaceSection({ sectionId, template, data, dataKey, context, bare }: Props) {
  const [showSource, setShowSource] = useState(false)
  const code = useMemo(
    () => interpolateDeckJsonTemplate(template, data, dataKey),
    [template, data, dataKey],
  )
  const validation = useMemo(() => parseSpec(code), [code])
  const disclosureScope = sectionId ? `deck-section:${sectionId}` : undefined
  const fenceProps = useMemo(
    () =>
      ({
        code,
        isIncomplete: false,
        language: 'json-render',
        disclosureScope,
      }) as unknown as JsonRenderFenceProps,
    [code, disclosureScope],
  )

  if ('error' in validation) {
    return (
      <div
        role="alert"
        data-deck-json-render-error
        data-deck-section-error
        className="space-y-1.5 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
      >
        <div className="flex items-center justify-between gap-2 font-medium">
          <span>Unable to render view</span>
          <button
            type="button"
            className="text-[11px] font-normal underline opacity-80 hover:opacity-100"
            onClick={() => setShowSource((v) => !v)}
          >
            {showSource ? 'Hide spec' : 'Show spec'}
          </button>
        </div>
        <p className="font-mono text-[11px] break-words text-danger/90">{validation.error}</p>
        {showSource && (
          <pre className="max-h-40 overflow-auto rounded bg-background/80 p-2 font-mono text-[11px] text-fg-secondary">
            {code}
          </pre>
        )}
      </div>
    )
  }

  return (
    <DeckInteractContext.Provider value={context}>
      {bare ? (
        <BareSurface.Provider value>
          <JsonRenderFence {...fenceProps} />
        </BareSurface.Provider>
      ) : (
        <JsonRenderFence {...fenceProps} />
      )}
    </DeckInteractContext.Provider>
  )
}

function lookupModel3dPath(slice: unknown, path: string): unknown {
  const direct = lookupPath(slice, path)
  if (direct !== undefined) return direct
  if (
    path.startsWith('data.') &&
    slice !== null &&
    typeof slice === 'object' &&
    !Array.isArray(slice) &&
    !Object.hasOwn(slice, 'data')
  ) {
    return lookupPath(slice, path.slice('data.'.length))
  }
  return undefined
}

function interpolateModel3dAst(node: unknown, slice: unknown): unknown {
  if (typeof node === 'string') {
    const exact = EXACT_PLACEHOLDER_RE.exec(node)
    if (exact) {
      const val = lookupModel3dPath(slice, exact[1]!.trim())
      if (val !== undefined && val !== null) {
        return sanitizeStructuredValue(val)
      }
      const fb = exact[2]
      if (fb !== undefined) {
        try {
          return JSON.parse(fb)
        } catch {
          return fb
        }
      }
      return null
    }
    return node.replace(PLACEHOLDER_RE, (_m, rawPath: string, fallback?: string) => {
      const val = lookupModel3dPath(slice, rawPath.trim())
      return formatPlaceholderValue(val, fallback)
    })
  }
  if (Array.isArray(node)) {
    return node.map((item) => interpolateModel3dAst(item, slice))
  }
  if (node !== null && typeof node === 'object') {
    const obj = node as Record<string, unknown>
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(obj)) {
      if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
      out[key] = interpolateModel3dAst(obj[key], slice)
    }
    return out
  }
  return node
}

/**
 * Interpolate a Deck `model_3d` `.scene3d` template against the live frame (design 236 §8.3,
 * contract §8). Supports both valid-JSON string placeholders (`"distance": "{{data.x}}"`) and
 * unquoted holes (`"distance": {{data.x}}`). Never evaluates forma scripts.
 */
export function interpolateDeckModel3dTemplate(
  template: string,
  data: unknown,
  dataKey?: string | null,
): string {
  const trimmedKey = typeof dataKey === 'string' && dataKey.trim() ? dataKey.trim() : null
  const sliceRes = resolveBindPath(data, trimmedKey)
  const sliceData = sliceRes.found ? sliceRes.value : trimmedKey ? null : data

  if (trimmedKey && sliceRes.found && !template.includes('{{')) {
    const v = sliceRes.value
    if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
      return JSON.stringify(sanitizeStructuredValue(v))
    }
  }

  try {
    const parsed: unknown = JSON.parse(template)
    if (parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return JSON.stringify(interpolateModel3dAst(parsed, sliceData))
    }
  } catch {
    // Fall through to raw-template hole substitution for unquoted `{{path}}` placeholders.
  }

  let out = ''
  let i = 0
  let inString = false
  let escaped = false
  while (i < template.length) {
    const ch = template[i]!
    if (inString) {
      if (escaped) {
        escaped = false
        out += ch
        i++
        continue
      }
      if (ch === '\\') {
        escaped = true
        out += ch
        i++
        continue
      }
      if (ch === '"') {
        inString = false
        out += ch
        i++
        continue
      }
    } else if (ch === '"') {
      inString = true
      out += ch
      i++
      continue
    }

    if (template.startsWith('{{', i)) {
      const end = template.indexOf('}}', i + 2)
      if (end !== -1) {
        const inside = template.slice(i + 2, end)
        const pipe = inside.indexOf('|')
        const rawPath = (pipe === -1 ? inside : inside.slice(0, pipe)).trim()
        const fallback = pipe === -1 ? undefined : inside.slice(pipe + 1)
        const val = lookupModel3dPath(sliceData, rawPath)
        if (inString) {
          const text = formatPlaceholderValue(val, fallback)
          const encoded = JSON.stringify(text)
          out += encoded === undefined ? '' : encoded.slice(1, -1)
        } else if (val !== undefined && val !== null) {
          const encoded = JSON.stringify(sanitizeStructuredValue(val))
          out += encoded === undefined ? 'null' : encoded
        } else {
          out += fallback !== undefined ? fallback.trim() : 'null'
        }
        i = end + 2
        continue
      }
    }

    out += ch
    i++
  }
  return out
}

type Model3dSectionProps = {
  sectionId?: string
  template: string
  data: unknown
  dataKey?: string | null
  height?: number | null
  bare?: boolean
}

/**
 * Renders a Deck `model_3d` section (design 236 §8.3, contract §8): interpolates `{{path}}` holes
 * against the live frame, validates as `.scene3d`, and mounts `Scene3DView` lazily. A bad frame
 * value surfaces an inline section error card instead of a blank stage.
 */
export function DeckModel3dSection({
  template,
  data,
  dataKey,
  height,
  bare,
}: Model3dSectionProps) {
  const [showSource, setShowSource] = useState(false)
  const code = useMemo(
    () => interpolateDeckModel3dTemplate(template, data, dataKey),
    [template, data, dataKey],
  )
  const validation = useMemo(() => parseScene3dJson(code), [code])

  if (!validation.ok) {
    const detail = validation.at ? `${validation.at}: ${validation.msg}` : validation.msg
    return (
      <div
        role="alert"
        data-deck-model3d-error
        data-deck-section-error
        className="space-y-1.5 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
      >
        <div className="flex items-center justify-between gap-2 font-medium">
          <span>Invalid 3D scene</span>
          <button
            type="button"
            className="text-[11px] font-normal underline opacity-80 hover:opacity-100"
            onClick={() => setShowSource((v) => !v)}
          >
            {showSource ? 'Hide spec' : 'Show spec'}
          </button>
        </div>
        <p className="font-mono text-[11px] break-words text-danger/90">{detail}</p>
        {showSource && (
          <pre className="max-h-40 overflow-auto rounded bg-background/80 p-2 font-mono text-[11px] text-fg-secondary">
            {code}
          </pre>
        )}
      </div>
    )
  }

  const effectiveHeight = height ?? 360
  const summary = sceneSummaryLine(validation.spec)

  return (
    <div data-deck-model3d="live">
      <span className="sr-only">
        {validation.spec.title ? `${validation.spec.title} — ` : ''}
        {summary}
        {validation.spec.caption ? `. ${validation.spec.caption}` : ''}
      </span>
      <Suspense
        fallback={
          <div
            style={{ height: effectiveHeight }}
            className="flex items-center justify-center rounded-xl border border-border-subtle bg-layer-1 text-xs text-fg-tertiary"
          >
            Loading 3D scene…
          </div>
        }
      >
        <LazyScene3DView spec={validation.spec} height={effectiveHeight} bare={bare} />
      </Suspense>
    </div>
  )
}

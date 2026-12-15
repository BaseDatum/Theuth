import type { Spec } from '@json-render/core'
import { parseSpec } from '@/components/chat/surface/parse'
import { openSpec } from '@/components/chat/surface/streaming'
import { MCP_EXCLUDED_COMPONENTS } from './registry-mcp'

const EXCLUDED_SET = new Set<string>(MCP_EXCLUDED_COMPONENTS)

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

/** Recursively strip `null` object properties so optional fields serialized as `null` pass strict Zod `.optional()`. */
function stripNullFields(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(stripNullFields)
  if (isRecord(v)) {
    const out: Record<string, unknown> = {}
    for (const [k, val] of Object.entries(v)) {
      if (val !== null) out[k] = stripNullFields(val)
    }
    return out
  }
  return v
}

/** Drop any excluded components from a partial spec (or reject a complete spec containing them). */
function filterExcludedPartial(spec: Spec | null): Spec | null {
  if (!spec) return null
  const kept: Spec['elements'] = {}
  for (const [id, el] of Object.entries(spec.elements)) {
    if (EXCLUDED_SET.has(el.type)) continue
    kept[id] = { ...el, children: [...(el.children ?? [])] }
  }
  for (const el of Object.values(kept)) {
    el.children = (el.children ?? []).filter((c) => c in kept)
  }
  if (!(spec.root in kept)) return null
  return { root: spec.root, elements: kept }
}

function findExcludedComponent(spec: Spec): string | null {
  for (const el of Object.values(spec.elements)) {
    if (EXCLUDED_SET.has(el.type)) return el.type
  }
  return null
}

/** Parse streaming partial `render_ui` arguments into a renderable partial `Spec`, keeping `prev` on failure. */
export function parsePartialToolInput(
  args: unknown,
  prev: Spec | null,
): { spec: Spec | null; title?: string } {
  if (!isRecord(args)) return { spec: prev }
  const title = typeof args.title === 'string' && args.title.trim() ? args.title : undefined
  const rawSpec = args.spec
  if (rawSpec === undefined || rawSpec === null) return { spec: prev, title }
  const serialized = typeof rawSpec === 'string' ? rawSpec : JSON.stringify(rawSpec)
  const next = filterExcludedPartial(openSpec(serialized, prev))
  return { spec: next ?? prev, title }
}

export type CompletePayloadResult =
  | { ok: true; spec: Spec; title?: string }
  | { ok: false; error: string; title?: string }

/** Parse complete `render_ui` arguments (`ontoolinput`) or `structuredContent` (`ontoolresult`). */
export function parseCompletePayload(payload: unknown): CompletePayloadResult {
  if (!isRecord(payload)) return { ok: false, error: 'Expected an object payload with "spec"' }
  const title = typeof payload.title === 'string' && payload.title.trim() ? payload.title : undefined
  const rawSpec = payload.spec
  if (rawSpec === undefined || rawSpec === null) {
    return { ok: false, error: 'Missing "spec" in render_ui payload', title }
  }
  const serialized =
    typeof rawSpec === 'string' ? rawSpec : JSON.stringify(stripNullFields(rawSpec))
  const parsed = parseSpec(serialized)
  if ('error' in parsed) {
    return { ok: false, error: parsed.error, title }
  }
  const excluded = findExcludedComponent(parsed.spec)
  if (excluded) {
    return {
      ok: false,
      error: `Component ${JSON.stringify(excluded)} is not available in the MCP App catalog`,
      title,
    }
  }
  return { ok: true, spec: parsed.spec, title }
}

/** Extract plain text from an MCP `CallToolResult.content` array. */
export function extractResultText(content: unknown): string {
  if (!Array.isArray(content)) return ''
  const lines: string[] = []
  for (const block of content) {
    if (isRecord(block) && block.type === 'text' && typeof block.text === 'string') {
      lines.push(block.text)
    }
  }
  return lines.join('\n').trim()
}

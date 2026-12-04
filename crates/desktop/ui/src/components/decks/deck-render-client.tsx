// Offscreen `deck_render` client runner (design doc 229): mirrors `lib/page-preview.ts` and
// `lib/fence-snapshot.ts` so an agent can SEE a live Deck without borrowing the user's screen.
//
// On `DeckRenderRequested` (`decks.render-requested@1`), the main desktop/web window answers
// `started`, mounts the existing Deck section renderers (`DeckSurfaceSection`, `DeckOpenUISection`,
// `DeckHtmlSection`, `DeckNoteSection`) offscreen at `width` with the Deck's last-good frame,
// waits for each section to settle (HTML: height message or 1.5 s; OpenUI / json_render / note:
// next animation frames + pending diagram settle), collects validation/parse/runtime/console/HTML
// `kind:"error"` errors, captures each section to PNG using the app's DOM→SVG `<foreignObject>`→
// Canvas rasterizer (`lib/diagram-export` + `lib/fence-snapshot` + `lib/base64`), and replies via
// `answer_deck_render`. `DeckRenderResolved` (`decks.render-resolved@1`) tears down any in-flight
// offscreen mount immediately.

import { Component, createRef, type ReactNode, type RefObject } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { parseScene3dJson } from '@/components/chat/Model3dFence'
import type { DeckInteractContextValue } from '@/components/chat/surface/deck-context'
import { encode as encodeBase64 } from '@/lib/base64'
import { rasterize } from '@/lib/diagram-export'
import { fitPng } from '@/lib/fence-snapshot'
import { clientKind } from '@/lib/page-preview'
import type { Appearance } from '@/lib/page-theme'
import { container } from '@/lib/platform'
import type { Client } from '@/rpc/bindings/method.artifact.input'
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'
import type { DeckHtmlSectionHandle, DeckHtmlStatusPayload } from './DeckHtmlSection'
import { resolveBindPath } from './deck-bind'
import {
  clampDeckHtmlHeight,
  DECK_BRIDGE_CHANNEL,
  DECK_HTML_MIN_HEIGHT,
} from './deck-html-bridge'
import {
  DEFAULT_SNAPSHOT_MAX_SIDE,
  DEFAULT_SNAPSHOT_SCALE,
  TARGET_SNAPSHOT_PNG_BASE64,
} from './deck-html-snapshot'
import type {
  BindStatus,
  DeckRuntimeStatus,
  InteractResponse,
  ScriptRevision,
  SectionKind,
} from './types'

type DeckRenderers = {
  themeVariables: typeof import('@/components/chat/FenceSnapshot').themeVariables
  parseSpec: typeof import('@/components/chat/surface/parse').parseSpec
  DeckHtmlSection: typeof import('./DeckHtmlSection').DeckHtmlSection
  DeckOpenUISection: typeof import('./DeckOpenUISection').DeckOpenUISection
  DeckModel3dSection: typeof import('./DeckSurfaceSection').DeckModel3dSection
  DeckSurfaceSection: typeof import('./DeckSurfaceSection').DeckSurfaceSection
  interpolateDeckJsonTemplate: typeof import('./DeckSurfaceSection').interpolateDeckJsonTemplate
  interpolateDeckModel3dTemplate: typeof import('./DeckSurfaceSection').interpolateDeckModel3dTemplate
  lookupPath: typeof import('./DeckSurfaceSection').lookupPath
  DeckNoteSection: typeof import('./deck-markdown').DeckNoteSection
  analyzeDeckOpenUISource: typeof import('./deck-openui-provider').analyzeDeckOpenUISource
}

let renderersCache: DeckRenderers | null = null
let renderersPromise: Promise<DeckRenderers> | null = null

/** Lazily load the heavy Deck section renderers (OpenUI, json-render, markdown/Streamdown, HTML) on first render request. */
export function loadDeckRenderers(): Promise<DeckRenderers> {
  if (renderersCache) return Promise.resolve(renderersCache)
  return (renderersPromise ??= Promise.all([
    import('@/components/chat/FenceSnapshot'),
    import('@/components/chat/surface/parse'),
    import('./DeckHtmlSection'),
    import('./DeckOpenUISection'),
    import('./DeckSurfaceSection'),
    import('./deck-markdown'),
    import('./deck-openui-provider'),
  ]).then(
    ([fenceSnap, surfaceParse, htmlSec, openuiSec, surfaceSec, mdSec, openuiProv]) => {
      renderersCache = {
        themeVariables: fenceSnap.themeVariables,
        parseSpec: surfaceParse.parseSpec,
        DeckHtmlSection: htmlSec.DeckHtmlSection,
        DeckOpenUISection: openuiSec.DeckOpenUISection,
        DeckModel3dSection: surfaceSec.DeckModel3dSection,
        DeckSurfaceSection: surfaceSec.DeckSurfaceSection,
        interpolateDeckJsonTemplate: surfaceSec.interpolateDeckJsonTemplate,
        interpolateDeckModel3dTemplate: surfaceSec.interpolateDeckModel3dTemplate,
        lookupPath: surfaceSec.lookupPath,
        DeckNoteSection: mdSec.DeckNoteSection,
        analyzeDeckOpenUISource: openuiProv.analyzeDeckOpenUISource,
      }
      return renderersCache
    },
    (err) => {
      renderersPromise = null
      throw err
    },
  ))
}

export const DECK_RENDER_REQUESTED_TOPIC = 'decks.render-requested@1'
export const DECK_RENDER_RESOLVED_TOPIC = 'decks.render-resolved@1'

/** Maximum sections rendered per request (matches backend `MAX_SECTIONS`). */
export const MAX_RENDER_SECTIONS = 12
/** Wait budget for HTML section height message before settling. */
export const HTML_SETTLE_MS = 1500
/** Brief grace period after HTML height arrives to collect trailing `kind:"error"` posts. */
export const HTML_POST_HEIGHT_GRACE_MS = 80
/** Timeout for bridge-assisted self-snapshot from a sandboxed HTML iframe (mirrors `DECK_HTML_SNAPSHOT_TIMEOUT_MS`). */
export const HTML_SNAPSHOT_TIMEOUT_MS = 3_000
/** Default raster scale for HTML iframe self-snapshots (matches `captureDomElementToPng`). */
const HTML_SNAPSHOT_SCALE = DEFAULT_SNAPSHOT_SCALE
/** Fallback wait when `requestAnimationFrame` is paused in a hidden window. */
export const FRAME_FALLBACK_MS = 120
/** Wait budget for pending async diagrams inside `note` / `openui` sections. */
export const ASYNC_SECTION_SETTLE_MS = 1500
/** Hard overall client timeout before answering `failed` (backend gives up at 20 s). */
export const TOTAL_RENDER_MS = 18_000
/** Max errors retained per section. */
const MAX_SECTION_ERRORS = 20
/** Horizontal/vertical padding inside each offscreen section snapshot frame. */
const SECTION_PAD_PX = 12
/** Max wait for `document.fonts.ready`. */
const FONTS_MS = 800

export type DeckRenderSectionInput = {
  section_id: string
  alias: string
  title: string
  kind: SectionKind
  content: string
  data_key?: string | null
  height?: number | null
  bind_status: BindStatus
}

export type DeckRenderRequestedEvent = {
  type: 'DeckRenderRequested'
  id: string
  session: string
  deck_id: string
  title: string
  width: number
  appearance?: Appearance | null
  frame?: unknown
  last_frame_at?: string | null
  runtime: DeckRuntimeStatus
  active_script?: ScriptRevision | null
  sections: DeckRenderSectionInput[]
}

export type DeckRenderResolvedEvent = {
  type: 'DeckRenderResolved'
  id: string
}

export type DeckRenderSectionAnswer = {
  section_id: string
  title: string
  kind: SectionKind
  height: number
  png_base64: string | null
  errors: string[]
  bind_status: BindStatus
}

export type DeckRenderAnswer =
  | { kind: 'started'; client: Client }
  | { kind: 'done'; sections: DeckRenderSectionAnswer[]; client: Client }
  | { kind: 'failed'; reason: string }

export type SectionCaptureFn = (
  element: HTMLElement,
  meta: {
    section: DeckRenderSectionInput
    width: number
    height: number
    appearance: Appearance
    background: string
  },
) => Promise<string | null>

export type DeckRenderRunnerDeps = {
  captureSection?: SectionCaptureFn
  htmlSettleMs?: number
  htmlPostHeightGraceMs?: number
  htmlSnapshotTimeoutMs?: number
  frameFallbackMs?: number
  asyncSectionSettleMs?: number
  totalRenderMs?: number
  client?: Client
  answer?: (id: string, reply: DeckRenderAnswer, session: string) => void | Promise<unknown>
}

type RawOn = (topic: string, type: string, cb: (event: unknown) => void) => () => void

type DeckRenderApi = {
  answer_deck_render?: (
    id: string,
    answer: DeckRenderAnswer,
    session?: string | null,
  ) => Promise<boolean>
}

const INERT_INTERACT_CONTEXT: DeckInteractContextValue = {
  deckId: '',
  scriptRev: null,
  runtimeState: 'stopped',
  stale: false,
  busy: false,
  pinned: true,
  lastResult: null,
  invokeAction: async () => null,
  controlRuntime: async () => undefined,
}

const NOOP_INVOKE_ACTION = async (): Promise<InteractResponse | null> => null

class RenderErrorBoundary extends Component<
  { onError: (msg: string) => void; children: ReactNode },
  { hasError: boolean; message: string | null }
> {
  state = { hasError: false, message: null as string | null }

  static getDerivedStateFromError(err: unknown) {
    return {
      hasError: true,
      message: err instanceof Error ? err.message : String(err),
    }
  }

  componentDidCatch(err: unknown) {
    this.props.onError(err instanceof Error ? err.message : String(err))
  }

  render() {
    if (this.state.hasError) {
      return (
        <div
          role="alert"
          data-deck-section-error
          className="rounded-md border border-danger/30 bg-danger/10 px-2.5 py-2 text-xs text-danger"
        >
          Render error: {this.state.message ?? 'unknown error'}
        </div>
      )
    }
    return this.props.children
  }
}

function sliceSectionData(renderers: DeckRenderers, frame: unknown, dataKey?: string | null): unknown {
  if (!dataKey) return frame
  const sub = renderers.lookupPath(frame, dataKey)
  return sub === undefined ? null : sub
}

function pushUniqueError(list: string[], raw: string | null | undefined): void {
  const msg = typeof raw === 'string' ? raw.trim() : ''
  if (!msg || list.length >= MAX_SECTION_ERRORS) return
  if (!list.includes(msg)) list.push(msg)
}

function formatConsoleArgs(args: unknown[]): string {
  return args
    .map((a) => {
      if (a instanceof Error) return a.message || String(a)
      if (typeof a === 'string') return a
      try {
        return JSON.stringify(a)
      } catch {
        return String(a)
      }
    })
    .join(' ')
    .trim()
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => {
    window.setTimeout(resolve, ms)
  })
}

/** Wait two animation frames, bounded by `fallbackMs` so a hidden window never stalls. */
function waitAnimationFrames(count: number, fallbackMs: number): Promise<void> {
  if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
    return sleep(Math.min(20, fallbackMs))
  }
  const rafs = new Promise<void>((resolve) => {
    let remaining = Math.max(1, count)
    const step = () => {
      remaining -= 1
      if (remaining <= 0) resolve()
      else window.requestAnimationFrame(step)
    }
    window.requestAnimationFrame(step)
  })
  return Promise.race([rafs, sleep(fallbackMs)])
}

function fontsReady(): Promise<unknown> {
  if (typeof document === 'undefined' || !('fonts' in document) || !document.fonts?.ready) {
    return Promise.resolve()
  }
  return Promise.race([document.fonts.ready.catch(() => undefined), sleep(FONTS_MS)])
}

/** Collect static/DOM validation & runtime errors shown inside a mounted section container. */
export function collectDomErrors(containerEl: HTMLElement): string[] {
  const out: string[] = []
  const errorNodes = containerEl.querySelectorAll('[data-deck-section-error]')
  for (const node of errorNodes) {
    const items = node.querySelectorAll('li, p')
    if (items.length > 0) {
      for (const item of items) {
        pushUniqueError(out, item.textContent)
      }
    } else {
      pushUniqueError(out, node.textContent)
    }
  }
  return out
}

const FORBIDDEN_PATH_SEGMENTS = new Set(['__proto__', 'constructor', 'prototype'])
const PLACEHOLDER_RE = /\{\{([^}|]+?)(?:\|([^}]*))?\}\}/g
const EXACT_PLACEHOLDER_RE = /^\{\{([^}|]+?)(?:\|([^}]*))?\}\}$/
const MAX_STRUCTURED_DEPTH = 16

function lookupPathLite(data: unknown, path: string): unknown {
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

function lookupModel3dPathLite(slice: unknown, path: string): unknown {
  const direct = lookupPathLite(slice, path)
  if (direct !== undefined) return direct
  if (
    path.startsWith('data.') &&
    slice !== null &&
    typeof slice === 'object' &&
    !Array.isArray(slice) &&
    !Object.hasOwn(slice, 'data')
  ) {
    return lookupPathLite(slice, path.slice('data.'.length))
  }
  return undefined
}

function sanitizeStructuredValueLite(value: unknown, depth = 0, ancestors = new Set<object>()): unknown {
  if (depth > MAX_STRUCTURED_DEPTH) return null
  if (value === null || typeof value === 'boolean' || typeof value === 'string') return value
  if (typeof value === 'number') return Number.isFinite(value) ? value : null
  if (typeof value !== 'object') return null
  if (ancestors.has(value)) return null
  ancestors.add(value)
  try {
    if (Array.isArray(value)) return value.map((item) => sanitizeStructuredValueLite(item, depth + 1, ancestors))
    const obj = value as Record<string, unknown>
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(obj)) {
      if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
      const v = obj[key]
      if (v === undefined || typeof v === 'function' || typeof v === 'symbol') continue
      out[key] = sanitizeStructuredValueLite(v, depth + 1, ancestors)
    }
    return out
  } finally {
    ancestors.delete(value)
  }
}

function formatPlaceholderLite(val: unknown, fallback?: string): string {
  if (val === undefined || val === null) return fallback ?? ''
  if (typeof val === 'string') return val
  if (typeof val === 'number' || typeof val === 'boolean') return String(val)
  try {
    return JSON.stringify(val) ?? fallback ?? ''
  } catch {
    return fallback ?? ''
  }
}

function interpolateModel3dAstLite(node: unknown, slice: unknown): unknown {
  if (typeof node === 'string') {
    const exact = EXACT_PLACEHOLDER_RE.exec(node)
    if (exact) {
      const val = lookupModel3dPathLite(slice, exact[1]!.trim())
      if (val !== undefined && val !== null) return sanitizeStructuredValueLite(val)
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
    return node.replace(PLACEHOLDER_RE, (_m, rawPath: string, fallback?: string) =>
      formatPlaceholderLite(lookupModel3dPathLite(slice, rawPath.trim()), fallback),
    )
  }
  if (Array.isArray(node)) return node.map((item) => interpolateModel3dAstLite(item, slice))
  if (node !== null && typeof node === 'object') {
    const obj = node as Record<string, unknown>
    const out: Record<string, unknown> = {}
    for (const key of Object.keys(obj)) {
      if (FORBIDDEN_PATH_SEGMENTS.has(key)) continue
      out[key] = interpolateModel3dAstLite(obj[key], slice)
    }
    return out
  }
  return node
}

function interpolateModel3dTemplateLite(template: string, data: unknown, dataKey?: string | null): string {
  const trimmedKey = typeof dataKey === 'string' && dataKey.trim() ? dataKey.trim() : null
  const sliceRes = resolveBindPath(data, trimmedKey)
  const sliceData = sliceRes.found ? sliceRes.value : trimmedKey ? null : data
  if (trimmedKey && sliceRes.found && !template.includes('{{')) {
    const v = sliceRes.value
    if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
      return JSON.stringify(sanitizeStructuredValueLite(v))
    }
  }
  try {
    const parsed: unknown = JSON.parse(template)
    if (parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return JSON.stringify(interpolateModel3dAstLite(parsed, sliceData))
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
      if (escaped) { escaped = false; out += ch; i++; continue }
      if (ch === '\\') { escaped = true; out += ch; i++; continue }
      if (ch === '"') { inString = false; out += ch; i++; continue }
    } else if (ch === '"') {
      inString = true; out += ch; i++; continue
    }
    if (template.startsWith('{{', i)) {
      const end = template.indexOf('}}', i + 2)
      if (end !== -1) {
        const inside = template.slice(i + 2, end)
        const pipe = inside.indexOf('|')
        const rawPath = (pipe === -1 ? inside : inside.slice(0, pipe)).trim()
        const fallback = pipe === -1 ? undefined : inside.slice(pipe + 1)
        const val = lookupModel3dPathLite(sliceData, rawPath)
        if (inString) {
          const encoded = JSON.stringify(formatPlaceholderLite(val, fallback))
          out += encoded === undefined ? '' : encoded.slice(1, -1)
        } else if (val !== undefined && val !== null) {
          out += JSON.stringify(sanitizeStructuredValueLite(val)) ?? 'null'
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

function collectStaticSectionErrorsWith(
  renderers: DeckRenderers | null,
  section: DeckRenderSectionInput,
  frame: unknown,
  activeScript: ScriptRevision | null | undefined,
  deckId: string,
): string[] {
  const out: string[] = []
  if (section.kind === 'json_render' && renderers) {
    const code = renderers.interpolateDeckJsonTemplate(section.content, frame, section.data_key)
    const parsed = renderers.parseSpec(code)
    if ('error' in parsed && parsed.error) {
      pushUniqueError(out, parsed.error)
    }
  } else if (section.kind === 'model_3d') {
    const code = renderers
      ? renderers.interpolateDeckModel3dTemplate(section.content, frame, section.data_key)
      : interpolateModel3dTemplateLite(section.content, frame, section.data_key)
    const parsed = parseScene3dJson(code)
    if (!parsed.ok) {
      pushUniqueError(out, parsed.at ? `${parsed.at}: ${parsed.msg}` : parsed.msg)
    }
  } else if (section.kind === 'openui' && renderers) {
    const approved = activeScript?.status === 'approved' ? activeScript : null
    const analysis = renderers.analyzeDeckOpenUISource(section.content, deckId, approved)
    if (!analysis.ok) {
      for (const d of analysis.diagnostics) {
        pushUniqueError(out, d.at ? `${d.at}: ${d.message}` : d.message)
      }
    }
  }
  return out
}

/** Collect pre-mount static errors (json-render validation, OpenUI static analysis, model_3d schema). */
export function collectStaticSectionErrors(
  section: DeckRenderSectionInput,
  frame: unknown,
  activeScript: ScriptRevision | null | undefined,
  deckId: string,
): string[] {
  return collectStaticSectionErrorsWith(renderersCache, section, frame, activeScript, deckId)
}

// ---------------------------------------------------------------------------
// DOM → SVG `<foreignObject>` → Canvas PNG capture (mirrors FenceSnapshot.tsx)
// ---------------------------------------------------------------------------

function declarations(cs: CSSStyleDeclaration): string {
  let css = ''
  for (let i = 0; i < cs.length; i++) {
    const prop = cs[i]
    if (prop && !prop.startsWith('--')) {
      css += `${prop}:${cs.getPropertyValue(prop)};`
    }
  }
  return css
}

function inlineDomForSnapshot(
  src: HTMLElement,
  background: string,
): { node: HTMLElement; css: string } {
  let css = ''
  let n = 0
  const walk = (el: Element, top: boolean): Node => {
    if (el instanceof HTMLCanvasElement) {
      try {
        const img = document.createElement('img')
        img.src = el.toDataURL()
        img.setAttribute('style', `width:${el.clientWidth}px;height:${el.clientHeight}px`)
        return img
      } catch {
        // Fall through to clone if canvas is tainted.
      }
    }
    const out = el.cloneNode(false) as Element
    const cs = getComputedStyle(el)
    let style = `${declarations(cs)}scrollbar-width:none;`
    if (el instanceof HTMLElement || el instanceof SVGElement) {
      for (const p of el.style) {
        if (p.startsWith('--')) style += `${p}:${el.style.getPropertyValue(p)};`
      }
    }
    if (top) {
      for (let i = 0; i < cs.length; i++) {
        const prop = cs[i]
        if (prop && prop.startsWith('--')) style += `${prop}:${cs.getPropertyValue(prop)};`
      }
      style += `background-color:${background};margin:0;`
    }
    out.setAttribute('style', style)
    for (const pseudo of ['::before', '::after'] as const) {
      const ps = getComputedStyle(el, pseudo)
      if (ps.content === 'none' || ps.content === 'normal' || !ps.content) continue
      const cls = `deck-snap-p${n++}`
      out.setAttribute('class', `${out.getAttribute('class') ?? ''} ${cls}`.trim())
      let body = ''
      for (let i = 0; i < ps.length; i++) {
        const prop = ps[i]
        if (prop) body += `${prop}:${ps.getPropertyValue(prop)};`
      }
      css += `.${cls}${pseudo}{${body}}`
    }
    if (el instanceof HTMLInputElement) {
      out.setAttribute('value', el.value)
      if (el.checked) out.setAttribute('checked', '')
    } else if (el instanceof HTMLTextAreaElement) {
      out.textContent = el.value
    } else if (
      el instanceof HTMLImageElement &&
      el.complete &&
      el.naturalWidth &&
      !el.src.startsWith('data:')
    ) {
      try {
        const c = document.createElement('canvas')
        c.width = el.naturalWidth
        c.height = el.naturalHeight
        c.getContext('2d')?.drawImage(el, 0, 0)
        out.setAttribute('src', c.toDataURL())
        out.removeAttribute('srcset')
      } catch {
        // Tainted image stays as-is.
      }
    }
    if (!(el instanceof HTMLTextAreaElement)) {
      for (const child of el.childNodes) {
        if (child instanceof Element) {
          if (child.localName !== 'script') out.appendChild(walk(child, false))
        } else if (child.nodeType === Node.TEXT_NODE) {
          out.appendChild(child.cloneNode())
        }
      }
    }
    return out
  }
  return { node: walk(src, true) as HTMLElement, css }
}

/** Default DOM-to-PNG section capture reusing `lib/diagram-export.ts` (`rasterize`), `lib/fence-snapshot.ts` (`fitPng`), and `lib/base64.ts` (`encode`). */
export const captureDomElementToPng: SectionCaptureFn = async (element, meta) => {
  if (typeof XMLSerializer === 'undefined' || typeof Image === 'undefined') return null
  const box = element.getBoundingClientRect()
  const width = Math.max(1, Math.ceil(box.width || meta.width))
  const height = Math.max(1, Math.ceil(box.height || meta.height || DECK_HTML_MIN_HEIGHT))
  const { node, css } = inlineDomForSnapshot(element, meta.background)
  const xhtml = new XMLSerializer().serializeToString(node)
  const style = css ? `<style>${css.replace(/]]>/g, ']]&gt;')}</style>` : ''
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">${style}<foreignObject x="0" y="0" width="${width}" height="${height}">${xhtml}</foreignObject></svg>`

  const outcome = await fitPng(width, height, 1.5, async (scale) => {
    const blob = await rasterize({ svg, width, height }, scale)
    return new Uint8Array(await blob.arrayBuffer())
  })
  if ('png' in outcome) {
    return encodeBase64(outcome.png)
  }
  return null
}

/** Decode a base64 PNG string into an `HTMLImageElement` with a bounded timeout. */
function loadPngBase64Image(pngBase64: string, timeoutMs = 1500): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    if (typeof Image === 'undefined') {
      reject(new Error('Image unavailable'))
      return
    }
    let settled = false
    const timer = window.setTimeout(() => {
      if (settled) return
      settled = true
      reject(new Error('PNG decode timed out'))
    }, timeoutMs)
    const img = new Image()
    img.onload = () => {
      if (settled) return
      settled = true
      window.clearTimeout(timer)
      resolve(img)
    }
    img.onerror = () => {
      if (settled) return
      settled = true
      window.clearTimeout(timer)
      reject(new Error('PNG decode failed'))
    }
    img.src = `data:image/png;base64,${pngBase64}`
  })
}

/**
 * Vertically stack a host-side error banner PNG above an HTML iframe snapshot PNG.
 * Falls back cleanly to `bottomPngBase64` if canvas/image compositing is unavailable.
 */
export async function compositeVerticalPngs(
  topPngBase64: string,
  bottomPngBase64: string,
  background: string,
  gapPx = 8,
): Promise<string> {
  try {
    const [topImg, bottomImg] = await Promise.all([
      loadPngBase64Image(topPngBase64),
      loadPngBase64Image(bottomPngBase64),
    ])
    const topW = topImg.naturalWidth || topImg.width || 0
    const topH = topImg.naturalHeight || topImg.height || 0
    const botW = bottomImg.naturalWidth || bottomImg.width || 0
    const botH = bottomImg.naturalHeight || bottomImg.height || 0
    if (topW <= 0 || topH <= 0 || botW <= 0 || botH <= 0) return bottomPngBase64

    const rawW = Math.max(topW, botW)
    const rawH = topH + gapPx + botH
    const initialScale = Math.min(
      1,
      DEFAULT_SNAPSHOT_MAX_SIDE / rawW,
      DEFAULT_SNAPSHOT_MAX_SIDE / rawH,
    )
    const scaleSteps = [initialScale, initialScale * 0.75, initialScale * 0.5, initialScale * 0.25]

    for (const s of scaleSteps) {
      const cw = Math.max(1, Math.round(rawW * s))
      const ch = Math.max(1, Math.round(rawH * s))
      const canvas = document.createElement('canvas')
      canvas.width = cw
      canvas.height = ch
      const ctx = canvas.getContext('2d')
      if (!ctx) return bottomPngBase64
      if (background) {
        ctx.fillStyle = background
        ctx.fillRect(0, 0, cw, ch)
      }
      ctx.drawImage(topImg, 0, 0, Math.round(topW * s), Math.round(topH * s))
      ctx.drawImage(
        bottomImg,
        0,
        Math.round((topH + gapPx) * s),
        Math.round(botW * s),
        Math.round(botH * s),
      )
      const dataUrl = canvas.toDataURL('image/png')
      const prefix = 'data:image/png;base64,'
      if (!dataUrl.startsWith(prefix)) return bottomPngBase64
      const b64 = dataUrl.slice(prefix.length)
      if (b64.length > 0 && b64.length <= TARGET_SNAPSHOT_PNG_BASE64) {
        return b64
      }
    }
    return bottomPngBase64
  } catch {
    return bottomPngBase64
  }
}

// ---------------------------------------------------------------------------
// Per-section mount, settle, error collection, and capture
// ---------------------------------------------------------------------------

function buildHtmlStatus(req: DeckRenderRequestedEvent): DeckHtmlStatusPayload {
  return {
    state: req.runtime?.state ?? 'stopped',
    last_frame_at: req.last_frame_at ?? req.runtime?.last_ok_at ?? null,
    error: req.runtime?.last_error ?? null,
  }
}

function renderSectionNode(
  renderers: DeckRenderers,
  req: DeckRenderRequestedEvent,
  section: DeckRenderSectionInput,
  appearance: Appearance,
  htmlSectionRef: RefObject<DeckHtmlSectionHandle | null>,
  onBoundaryError: (msg: string) => void,
): ReactNode {
  const frame = req.frame ?? null
  const slicedData = sliceSectionData(renderers, frame, section.data_key)
  let inner: ReactNode
  if (section.kind === 'json_render') {
    const ctx: DeckInteractContextValue = {
      ...INERT_INTERACT_CONTEXT,
      deckId: req.deck_id,
      scriptRev: req.runtime?.active_rev ?? null,
      runtimeState: req.runtime?.state ?? 'stopped',
      stale: req.runtime?.stale ?? false,
    }
    const { DeckSurfaceSection } = renderers
    inner = (
      <DeckSurfaceSection
        sectionId={section.section_id}
        template={section.content}
        data={frame}
        dataKey={section.data_key}
        context={ctx}
      />
    )
  } else if (section.kind === 'model_3d') {
    const { DeckModel3dSection } = renderers
    inner = (
      <DeckModel3dSection
        sectionId={section.section_id}
        template={section.content}
        data={frame}
        dataKey={section.data_key}
        height={section.height}
      />
    )
  } else if (section.kind === 'openui') {
    const { DeckOpenUISection } = renderers
    inner = (
      <DeckOpenUISection
        deckId={req.deck_id}
        sectionId={section.section_id}
        source={section.content}
        dataKey={section.data_key}
        data={slicedData}
        dataVersion={1}
        lastFrameAt={req.last_frame_at ?? null}
        runtime={req.runtime}
        activeScript={req.active_script ?? null}
        pinned={true}
        interactive={false}
        invokeAction={NOOP_INVOKE_ACTION}
      />
    )
  } else if (section.kind === 'html') {
    const { DeckHtmlSection } = renderers
    inner = (
      <DeckHtmlSection
        ref={htmlSectionRef}
        sectionId={section.section_id}
        title={section.title}
        html={section.content}
        data={slicedData}
        status={buildHtmlStatus(req)}
        appearance={appearance}
        maxHeight={section.height ?? null}
        compact={false}
        pinned={true}
        interactive={false}
      />
    )
  } else {
    const { DeckNoteSection } = renderers
    inner = <DeckNoteSection content={section.content} data={slicedData} />
  }

  return <RenderErrorBoundary onError={onBoundaryError}>{inner}</RenderErrorBoundary>
}

async function renderOneSection(
  renderers: DeckRenderers,
  req: DeckRenderRequestedEvent,
  section: DeckRenderSectionInput,
  hostFrame: HTMLElement,
  appearance: Appearance,
  background: string,
  deps: Required<
    Pick<
      DeckRenderRunnerDeps,
      | 'captureSection'
      | 'htmlSettleMs'
      | 'htmlPostHeightGraceMs'
      | 'htmlSnapshotTimeoutMs'
      | 'frameFallbackMs'
      | 'asyncSectionSettleMs'
    >
  >,
  isCancelled: () => boolean,
): Promise<DeckRenderSectionAnswer> {
  const errors = collectStaticSectionErrorsWith(renderers, section, req.frame ?? null, req.active_script, req.deck_id)
  const htmlSectionRef = createRef<DeckHtmlSectionHandle>()

  const wrapper = document.createElement('div')
  wrapper.setAttribute('data-deck-render-section', section.section_id)
  wrapper.setAttribute('data-deck-render-kind', section.kind)
  wrapper.style.cssText = `display:flow-root;box-sizing:border-box;width:${req.width}px;padding:${SECTION_PAD_PX}px;background-color:${background};color:var(--foreground);`
  hostFrame.append(wrapper)

  let htmlReportedHeight: number | null = null
  let resolveHtmlSettled: (() => void) | null = null
  let htmlGraceTimer: number | undefined

  const onWindowMessage = (ev: MessageEvent) => {
    if (section.kind !== 'html') return
    const iframe = wrapper.querySelector('iframe')
    if (iframe && iframe.contentWindow && ev.source && ev.source !== iframe.contentWindow) return
    const data = ev.data
    if (!data || typeof data !== 'object') return
    const msg = data as Record<string, unknown>
    if (msg.channel !== DECK_BRIDGE_CHANNEL) return

    if (msg.kind === 'error') {
      const text = typeof msg.message === 'string' ? msg.message : ''
      const line = typeof msg.line === 'number' && Number.isFinite(msg.line) ? Math.trunc(msg.line) : undefined
      if (text) {
        pushUniqueError(errors, line ? `Line ${line}: ${text}` : text)
      }
      return
    }
    if (msg.kind === 'height' || msg.kind === 'resize') {
      const rawPx = msg.kind === 'height' ? msg.px : msg.height
      const clamped = clampDeckHtmlHeight(rawPx, false, section.height ?? null)
      if (clamped !== null) {
        htmlReportedHeight = clamped
        if (htmlGraceTimer === undefined) {
          htmlGraceTimer = window.setTimeout(() => {
            resolveHtmlSettled?.()
          }, deps.htmlPostHeightGraceMs)
        }
      }
    }
  }

  // Capture `console.error` calls emitted while mounting/settling this section.
  const origConsoleError = console.error
  const captureConsoleError = (...args: unknown[]) => {
    const formatted = formatConsoleArgs(args)
    if (formatted && !formatted.includes('was not wrapped in act(')) {
      pushUniqueError(errors, formatted)
    }
    origConsoleError.apply(console, args)
  }

  let root: Root | null = null
  try {
    window.addEventListener('message', onWindowMessage)
    console.error = captureConsoleError

    root = createRoot(wrapper, {
      onUncaughtError: (err) => {
        pushUniqueError(errors, err instanceof Error ? err.message : String(err))
      },
    })
    root.render(
      renderSectionNode(renderers, req, section, appearance, htmlSectionRef, (msg) => {
        pushUniqueError(errors, msg)
      }),
    )

    if (section.kind === 'html') {
      await waitAnimationFrames(2, deps.frameFallbackMs)
      if (!isCancelled() && htmlReportedHeight === null) {
        await new Promise<void>((resolve) => {
          const timer = window.setTimeout(() => {
            resolveHtmlSettled = null
            resolve()
          }, deps.htmlSettleMs)
          resolveHtmlSettled = () => {
            window.clearTimeout(timer)
            resolveHtmlSettled = null
            resolve()
          }
        })
      }
      await waitAnimationFrames(1, deps.frameFallbackMs)
    } else {
      // Wait for React commit + layout animation frames (openui / json_render / note).
      await waitAnimationFrames(2, deps.frameFallbackMs)
      // If a note or openui section contains async diagram placeholders (`[data-snapshot-pending]`),
      // poll briefly until they settle or hit `asyncSectionSettleMs`.
      const deadline = Date.now() + deps.asyncSectionSettleMs
      while (!isCancelled() && wrapper.querySelector('[data-snapshot-pending]') && Date.now() < deadline) {
        await sleep(50)
      }
      await waitAnimationFrames(1, deps.frameFallbackMs)
    }

    // Collect any rendered inline error alerts (DeckSurfaceSection, DeckOpenUISection, DeckHtmlSection).
    for (const domErr of collectDomErrors(wrapper)) {
      pushUniqueError(errors, domErr)
    }

    const iframeEl = section.kind === 'html' ? wrapper.querySelector('iframe') : null
    const iframeAttrHeight = iframeEl?.getAttribute('data-deck-html-height')
    const parsedAttrHeight = iframeAttrHeight ? Number(iframeAttrHeight) : NaN
    const boxHeight = Math.round(wrapper.getBoundingClientRect().height || wrapper.scrollHeight || 0)
    let measuredHeight =
      section.kind === 'html'
        ? (htmlReportedHeight ??
            (Number.isFinite(parsedAttrHeight) && parsedAttrHeight > 0
              ? Math.round(parsedAttrHeight)
              : boxHeight || DECK_HTML_MIN_HEIGHT))
        : Math.max(0, boxHeight)

    let pngBase64: string | null = null
    if (!isCancelled()) {
      let usedHtmlSnapshot = false
      if (section.kind === 'html') {
        const frameWidth = Math.max(
          1,
          Math.round(iframeEl?.getBoundingClientRect().width || req.width - SECTION_PAD_PX * 2),
        )
        try {
          const handle = htmlSectionRef.current
          if (!handle) {
            throw new Error('HTML section handle unavailable')
          }
          const snap = await handle.requestSnapshot(frameWidth, HTML_SNAPSHOT_SCALE, {
            background,
            timeoutMs: deps.htmlSnapshotTimeoutMs,
          })
          if (snap.errors) {
            for (const snapErr of snap.errors) {
              pushUniqueError(errors, snapErr)
            }
          }
          if (htmlReportedHeight === null && snap.height > 0) {
            const clampedSnapH = clampDeckHtmlHeight(snap.height, false, section.height ?? null)
            if (clampedSnapH !== null) measuredHeight = clampedSnapH
          }

          let finalPng = snap.png_base64
          const errorBanner = wrapper.querySelector<HTMLElement>('[data-deck-html-error]')
          if (errorBanner && !isCancelled()) {
            try {
              const bannerBox = errorBanner.getBoundingClientRect()
              const bannerPng = await deps.captureSection(errorBanner, {
                section,
                width: Math.max(1, Math.round(bannerBox.width || frameWidth)),
                height: Math.max(1, Math.round(bannerBox.height || 40)),
                appearance,
                background,
              })
              if (bannerPng) {
                finalPng = await compositeVerticalPngs(bannerPng, snap.png_base64, background, 6)
              }
            } catch {
              // Keep the frame snapshot even if banner capture/compositing fails.
            }
          }
          pngBase64 = finalPng
          usedHtmlSnapshot = true
        } catch (err) {
          const reason = err instanceof Error ? err.message : String(err)
          pushUniqueError(errors, `html snapshot unavailable: ${reason || 'unknown error'}`)
        }
      }

      if (!usedHtmlSnapshot && !isCancelled()) {
        try {
          pngBase64 = await deps.captureSection(wrapper, {
            section,
            width: req.width,
            height: measuredHeight,
            appearance,
            background,
          })
        } catch (err) {
          pushUniqueError(
            errors,
            `capture failed: ${err instanceof Error ? err.message : String(err)}`,
          )
        }
      }
    }

    return {
      section_id: section.section_id,
      title: section.title,
      kind: section.kind,
      height: measuredHeight,
      png_base64: pngBase64,
      errors,
      bind_status: section.bind_status,
    }
  } finally {
    console.error = origConsoleError
    window.clearTimeout(htmlGraceTimer)
    window.removeEventListener('message', onWindowMessage)
    const rootToUnmount = root
    // Defer unmount past current React commit just like `FenceSnapshot.tsx`.
    window.setTimeout(() => {
      try {
        rootToUnmount?.unmount()
      } catch {
        // Ignore unmount errors during teardown.
      }
      wrapper.remove()
    }, 0)
  }
}

/**
 * Execute one `DeckRenderRequested` offscreen and return the terminal `DeckRenderAnswer`
 * (`done` or `failed`). Exported directly for deterministic vitest testing.
 */
export async function renderDeckOffscreen(
  req: DeckRenderRequestedEvent,
  deps: DeckRenderRunnerDeps = {},
  signal?: AbortSignal,
): Promise<DeckRenderAnswer> {
  const client = deps.client ?? clientKind()
  const appearance: Appearance =
    req.appearance ??
    (typeof document !== 'undefined' && document.documentElement.classList.contains('dark')
      ? 'dark'
      : 'light')

  let renderers: DeckRenderers
  try {
    renderers = await loadDeckRenderers()
  } catch (err) {
    return {
      kind: 'failed',
      reason: err instanceof Error ? err.message : String(err),
    }
  }
  if (signal?.aborted) {
    return { kind: 'failed', reason: 'cancelled' }
  }

  const hostFrame = document.createElement('div')
  hostFrame.setAttribute('aria-hidden', 'true')
  hostFrame.setAttribute('data-deck-render-host', req.id)
  if (appearance === 'dark') hostFrame.classList.add('dark')
  else hostFrame.setAttribute('data-snapshot-light', '')

  let varsCss = ''
  try {
    varsCss = Object.entries(renderers.themeVariables(appearance))
      .map(([k, v]) => `${k}:${v};`)
      .join('')
  } catch {
    varsCss = ''
  }

  hostFrame.style.cssText = `position:fixed;left:-100000px;top:0;z-index:-1;opacity:0;pointer-events:none;width:${req.width}px;${varsCss}color:var(--foreground);background-color:var(--background);font-family:var(--font-sans, ui-sans-serif, system-ui, sans-serif);font-size:14px;line-height:20px`
  document.body.append(hostFrame)

  const resolvedDeps = {
    captureSection: deps.captureSection ?? captureDomElementToPng,
    htmlSettleMs: deps.htmlSettleMs ?? HTML_SETTLE_MS,
    htmlPostHeightGraceMs: deps.htmlPostHeightGraceMs ?? HTML_POST_HEIGHT_GRACE_MS,
    htmlSnapshotTimeoutMs: deps.htmlSnapshotTimeoutMs ?? HTML_SNAPSHOT_TIMEOUT_MS,
    frameFallbackMs: deps.frameFallbackMs ?? FRAME_FALLBACK_MS,
    asyncSectionSettleMs: deps.asyncSectionSettleMs ?? ASYNC_SECTION_SETTLE_MS,
  }

  try {
    await fontsReady()
    const computedBg =
      typeof getComputedStyle === 'function'
        ? getComputedStyle(hostFrame).getPropertyValue('--background').trim()
        : ''
    const background = computedBg || (appearance === 'dark' ? '#0f1115' : '#ffffff')

    const cappedSections = (req.sections ?? []).slice(0, MAX_RENDER_SECTIONS)
    const results: DeckRenderSectionAnswer[] = []
    for (const sec of cappedSections) {
      if (signal?.aborted) {
        return { kind: 'failed', reason: 'cancelled' }
      }
      const res = await renderOneSection(
        renderers,
        req,
        sec,
        hostFrame,
        appearance,
        background,
        resolvedDeps,
        () => signal?.aborted === true,
      )
      results.push(res)
    }

    return {
      kind: 'done',
      sections: results,
      client,
    }
  } catch (err) {
    return {
      kind: 'failed',
      reason: err instanceof Error ? err.message : String(err),
    }
  } finally {
    window.setTimeout(() => {
      hostFrame.remove()
    }, 0)
  }
}

function sendAnswerViaConnection(
  id: string,
  reply: DeckRenderAnswer,
  session: string,
): void {
  const { api, client } = useConnection.getState()
  const typedApi = api as unknown as DeckRenderApi | null
  if (typeof typedApi?.answer_deck_render === 'function') {
    void typedApi.answer_deck_render(id, reply, session).catch(() => {})
    return
  }
  if (client && typeof client.call === 'function') {
    void client.call('answer_deck_render', [id, reply, session]).catch(() => {})
  }
}

/**
 * Wire `decks.render-requested@1` and `decks.render-resolved@1` to the offscreen Deck renderer.
 * Call once in the main desktop/web window (never a popout, island, overlay, or iOS phone).
 * Returns the unsubscribe/cleanup function.
 */
export function installDeckRender(deps: DeckRenderRunnerDeps = {}): () => void {
  if (!deps.client && container() === 'ios') return () => {}

  const running = new Map<string, () => void>()
  const subscribe = on as unknown as RawOn
  const sendAnswer = deps.answer ?? sendAnswerViaConnection
  const totalRenderMs = deps.totalRenderMs ?? TOTAL_RENDER_MS

  const start = (e: DeckRenderRequestedEvent): (() => void) => {
    const client = deps.client ?? clientKind()
    const controller = new AbortController()
    let over = false

    const cancel = () => {
      if (over) return
      over = true
      window.clearTimeout(timer)
      controller.abort()
      running.delete(e.id)
    }

    const finish = (reply: DeckRenderAnswer) => {
      if (over) return
      over = true
      window.clearTimeout(timer)
      running.delete(e.id)
      void Promise.resolve(sendAnswer(e.id, reply, e.session)).catch(() => {})
    }

    // Immediately acknowledge so the engine extends the 2 s no-renderer check to 20 s.
    void Promise.resolve(sendAnswer(e.id, { kind: 'started', client }, e.session)).catch(() => {})

    const timer = window.setTimeout(() => {
      controller.abort()
      finish({ kind: 'failed', reason: `render did not complete within ${totalRenderMs / 1000} s` })
    }, totalRenderMs)

    void renderDeckOffscreen(e, { ...deps, client }, controller.signal).then(
      (reply) => finish(reply),
      (err: unknown) =>
        finish({ kind: 'failed', reason: err instanceof Error ? err.message : String(err) }),
    )

    return cancel
  }

  const offs = [
    subscribe(DECK_RENDER_REQUESTED_TOPIC, 'DeckRenderRequested', (raw) => {
      const e = raw as DeckRenderRequestedEvent
      if (!e?.id || running.has(e.id)) return
      if (!deps.answer) {
        const st = useConnection.getState()
        if (!st.api && !st.client) return
      }
      running.set(e.id, start(e))
    }),
    subscribe(DECK_RENDER_RESOLVED_TOPIC, 'DeckRenderResolved', (raw) => {
      const e = raw as DeckRenderResolvedEvent
      if (!e?.id) return
      running.get(e.id)?.()
    }),
  ]

  return () => {
    for (const off of offs) off()
    for (const cancel of [...running.values()]) cancel()
  }
}

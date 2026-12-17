/**
 * Offscreen `widget_preview` client runner (T-820): mirrors `deck-render-client.tsx`
 * and `lib/page-preview.ts` so an agent can visually inspect its rendered widget PNG.
 *
 * Subscribes to `widgets.render-requested@1` and `widgets.render-resolved@1`,
 * mounts `<WidgetFrame>` offscreen at exact WidgetKit family dimensions, captures
 * a PNG via `rasterize` + `fitPng` + `encodeBase64`, and replies via `answer_widget_render`.
 */

import { Component, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { encode as encodeBase64 } from '@/lib/base64'
import { rasterize } from '@/lib/diagram-export'
import { fitPng } from '@/lib/fence-snapshot'
import { clientKind } from '@/lib/page-preview'
import type { Appearance } from '@/lib/page-theme'
import { container } from '@/lib/platform'
import type { Client } from '@/rpc/bindings/method.artifact.input'
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'
import { WidgetFrame } from './WidgetRenderer'
import { WIDGET_FAMILY_SIZE, type WidgetFamily, type WidgetSnapshot } from './types'

export const WIDGET_RENDER_REQUESTED_TOPIC = 'widgets.render-requested@1'
export const WIDGET_RENDER_RESOLVED_TOPIC = 'widgets.render-resolved@1'

const TOTAL_RENDER_MS = 12_000
const FRAME_FALLBACK_MS = 100
const DEFAULT_SCALE = 2

export type WidgetRenderRequestedEvent = {
  type: 'WidgetRenderRequested'
  id: string
  session: string
  widget_id: string
  name: string
  family: WidgetFamily
  appearance?: Appearance | null
  snapshot: WidgetSnapshot
}

export type WidgetRenderResolvedEvent = {
  type: 'WidgetRenderResolved'
  id: string
}

export type WidgetRenderAnswer =
  | { kind: 'started'; client: Client }
  | {
      kind: 'done'
      width: number
      height: number
      png_base64: string | null
      errors: string[]
      client: Client
    }
  | { kind: 'failed'; reason: string }

type RawOn = (topic: string, type: string, handler: (ev: unknown) => void) => () => void

export type WidgetRenderDeps = {
  client?: Client
  answer?: (id: string, reply: WidgetRenderAnswer, session: string) => void | Promise<void>
  rasterizeNode?: (el: HTMLElement, width: number, height: number) => Promise<string | null>
  totalRenderMs?: number
}

class WidgetRenderBoundary extends Component<
  { onError: (msg: string) => void; children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  componentDidCatch(err: Error) {
    this.props.onError(err?.message || String(err))
  }

  render() {
    return this.state.failed ? null : this.props.children
  }
}

function resolveAppearance(explicit: Appearance | null | undefined): 'dark' | 'light' {
  if (explicit === 'dark' || explicit === 'light') return explicit
  if (typeof document !== 'undefined') {
    const cls = document.documentElement.classList
    if (cls.contains('light')) return 'light'
    if (cls.contains('dark')) return 'dark'
  }
  return 'dark'
}

function nextFrame(signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    let done = false
    const finish = () => {
      if (done) return
      done = true
      window.clearTimeout(fallback)
      signal.removeEventListener('abort', finish)
      resolve()
    }
    const fallback = window.setTimeout(finish, FRAME_FALLBACK_MS)
    signal.addEventListener('abort', finish, { once: true })
    if (typeof window.requestAnimationFrame === 'function') {
      window.requestAnimationFrame(() => window.requestAnimationFrame(finish))
    } else {
      window.setTimeout(finish, 0)
    }
  })
}

async function defaultRasterize(el: HTMLElement, width: number, height: number): Promise<string | null> {
  if (typeof XMLSerializer === 'undefined' || typeof Image === 'undefined') return null
  const clone = el.cloneNode(true) as HTMLElement
  const xml = new XMLSerializer().serializeToString(clone)
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}"><foreignObject x="0" y="0" width="${width}" height="${height}"><div xmlns="http://www.w3.org/1999/xhtml">${xml}</div></foreignObject></svg>`
  const outcome = await fitPng(width, height, DEFAULT_SCALE, async (scale) => {
    const blob = await rasterize({ svg, width, height }, scale)
    return new Uint8Array(await blob.arrayBuffer())
  })
  if ('png' in outcome) {
    return encodeBase64(outcome.png)
  }
  return null
}

export async function renderWidgetOffscreen(
  req: WidgetRenderRequestedEvent,
  deps: WidgetRenderDeps & { client: Client },
  signal: AbortSignal,
): Promise<WidgetRenderAnswer> {
  const dims = WIDGET_FAMILY_SIZE[req.family] ?? WIDGET_FAMILY_SIZE.medium
  const appearance = resolveAppearance(req.appearance)
  const errors: string[] = []

  const host = document.createElement('div')
  host.style.position = 'fixed'
  host.style.left = '-10000px'
  host.style.top = '0'
  host.style.width = `${dims.width}px`
  host.style.height = `${dims.height}px`
  host.style.pointerEvents = 'none'
  host.style.zIndex = '-1'
  document.body.appendChild(host)

  let root: Root | null = null
  try {
    root = createRoot(host)
    root.render(
      <WidgetRenderBoundary onError={(msg) => errors.push(msg)}>
        <WidgetFrame snapshot={req.snapshot} family={req.family} appearance={appearance} />
      </WidgetRenderBoundary>,
    )

    await nextFrame(signal)
    if (signal.aborted) {
      return { kind: 'failed', reason: 'render aborted' }
    }

    const frameEl = (host.firstElementChild as HTMLElement | null) ?? host
    let pngBase64: string | null = null
    try {
      const raster = deps.rasterizeNode ?? defaultRasterize
      pngBase64 = await raster(frameEl, dims.width, dims.height)
    } catch (err) {
      errors.push(`PNG capture failed: ${err instanceof Error ? err.message : String(err)}`)
    }

    return {
      kind: 'done',
      width: dims.width,
      height: dims.height,
      png_base64: pngBase64,
      errors,
      client: deps.client,
    }
  } catch (err) {
    return {
      kind: 'failed',
      reason: err instanceof Error ? err.message : String(err),
    }
  } finally {
    try {
      root?.unmount()
    } catch {
      // ignore unmount errors
    }
    host.remove()
  }
}

function sendAnswerViaConnection(id: string, reply: WidgetRenderAnswer, session: string): void {
  const { api, client } = useConnection.getState()
  const typedApi = api as unknown as {
    answer_widget_render?: (id: string, answer: WidgetRenderAnswer, session: string | null) => Promise<boolean>
  } | null
  if (typeof typedApi?.answer_widget_render === 'function') {
    void typedApi.answer_widget_render(id, reply, session).catch(() => {})
    return
  }
  if (client && typeof client.call === 'function') {
    void client.call('answer_widget_render', [id, reply, session]).catch(() => {})
  }
}

/**
 * Wire `widgets.render-requested@1` and `widgets.render-resolved@1` to the offscreen widget
 * renderer. Call once in the main desktop/web window; returns the cleanup function.
 */
export function installWidgetRender(deps: WidgetRenderDeps = {}): () => void {
  if (!deps.client && container() === 'ios') return () => {}

  const running = new Map<string, () => void>()
  const subscribe = on as unknown as RawOn
  const sendAnswer = deps.answer ?? sendAnswerViaConnection
  const totalRenderMs = deps.totalRenderMs ?? TOTAL_RENDER_MS

  const start = (e: WidgetRenderRequestedEvent): (() => void) => {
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

    const finish = (reply: WidgetRenderAnswer) => {
      if (over) return
      over = true
      window.clearTimeout(timer)
      running.delete(e.id)
      void Promise.resolve(sendAnswer(e.id, reply, e.session)).catch(() => {})
    }

    void Promise.resolve(sendAnswer(e.id, { kind: 'started', client }, e.session)).catch(() => {})

    const timer = window.setTimeout(() => {
      controller.abort()
      finish({ kind: 'failed', reason: `render did not complete within ${totalRenderMs / 1000} s` })
    }, totalRenderMs)

    void renderWidgetOffscreen(e, { ...deps, client }, controller.signal).then(
      (reply) => finish(reply),
      (err: unknown) =>
        finish({ kind: 'failed', reason: err instanceof Error ? err.message : String(err) }),
    )

    return cancel
  }

  const offs = [
    subscribe(WIDGET_RENDER_REQUESTED_TOPIC, 'WidgetRenderRequested', (raw) => {
      const e = raw as WidgetRenderRequestedEvent
      if (!e?.id || running.has(e.id)) return
      if (!deps.answer) {
        const st = useConnection.getState()
        if (!st.api && !st.client) return
      }
      running.set(e.id, start(e))
    }),
    subscribe(WIDGET_RENDER_RESOLVED_TOPIC, 'WidgetRenderResolved', (raw) => {
      const e = raw as WidgetRenderResolvedEvent
      if (!e?.id) return
      running.get(e.id)?.()
    }),
  ]

  return () => {
    for (const off of offs) off()
    for (const cancel of [...running.values()]) cancel()
  }
}

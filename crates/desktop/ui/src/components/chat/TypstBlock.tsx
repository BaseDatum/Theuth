// Design 250 §4: a ```typst fence typeset by the engine (`typst_compile`, layout `inline`) under the app palette
// (`lib/typst-theme.ts`, re-requested when the theme flips), each page's SVG sanitised and drawn at its pt size
// (1 pt = 4/3 px), scaled down to the column when wider. While the fence streams its source shows dimmed; a source
// that does not compile shows a compact card with the first diagnostic, its hints and the source with the line marked.
import { useContext, useEffect, useState } from 'react'
import type { CustomRendererProps } from 'streamdown'
import { CopyButton } from '@/components/ui/copy-button'
import { LruCache } from '@/lib/diagram/elk'
import { useSnapshot } from '@/lib/snapshot-mode'
import { themeKey, useTypstTheme } from '@/lib/typst-theme'
import type { CompileOutput, Diag, Theme } from '@/lib/typst-types'
import { cn } from '@/lib/utils'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { FenceScope, useScopedDisclosure } from './disclosure'
import { FenceContext } from './surface/FenceContext'

/** CSS px per typst pt. */
const PX_PER_PT = 4 / 3

/** Elements an SVG from the engine never needs and a hostile source could abuse. */
const DROP: Record<string, true> = { script: true, foreignobject: true, iframe: true, object: true, embed: true, set: true, animate: true, handler: true, listener: true }
/** A `url(…)` that leaves the document (anything but a `#fragment`). */
const EXTERNAL_URL = /url\(\s*(?!['"]?#)[^)]*\)/gi
/** In-document references and the raster/vector images typst embeds inline. */
const SAFE_HREF = /^(#|data:image\/(png|jpe?g|gif|webp|svg\+xml)[;,])/i

/**
 * `svg` with nothing executable or external left: no `<script>`, `<foreignObject>` or animation elements, no `on*`
 * attributes, `href`/`xlink:href` only to `#fragments` or inline images, `url()` only to fragments. `''` when the
 * markup does not parse as SVG.
 */
export function sanitizeSvg(svg: string): string {
  const doc = new DOMParser().parseFromString(svg, 'image/svg+xml')
  const root = doc.documentElement
  if (root.localName !== 'svg' || doc.getElementsByTagName('parsererror').length) return ''
  for (const el of [...root.querySelectorAll('*')]) {
    if (DROP[el.localName.toLowerCase()]) {
      el.remove()
      continue
    }
    if (el.localName === 'style' && el.textContent) el.textContent = el.textContent.replace(EXTERNAL_URL, 'none').replace(/@import[^;]*;?/gi, '')
  }
  for (const el of [root, ...root.querySelectorAll('*')]) {
    for (const a of [...el.attributes]) {
      const name = a.name.toLowerCase()
      const value = a.value.replace(EXTERNAL_URL, 'none')
      if (name.startsWith('on')) el.removeAttribute(a.name)
      else if ((name === 'href' || name === 'xlink:href' || name === 'src') && !SAFE_HREF.test(a.value.trim())) el.removeAttribute(a.name)
      else if (value !== a.value) el.setAttribute(a.name, value)
    }
  }
  return new XMLSerializer().serializeToString(root)
}

/** One `typst_compile` call (250 §2): an inline-layout compile of `source` under `theme`. */
export const compileTypst = (api: Api, source: string, theme: Theme): Promise<CompileOutput> => api.typst_compile(source, 'inline', theme)

/** Compiles by `themeKey` + source, so a remounted block paints at once and a theme flip back is free. */
let cacheInst: LruCache<CompileOutput> | undefined
export const typstCache = (): LruCache<CompileOutput> => (cacheInst ??= new LruCache<CompileOutput>(64))
/** Compiles in flight by the same key: blocks showing the same source share one request. */
const inflight = new Map<string, Promise<CompileOutput>>()

function compileCached(api: Api, source: string, theme: Theme): Promise<CompileOutput> {
  const key = `${themeKey(theme)}\n${source}`
  const hit = typstCache().get(key)
  if (hit) return Promise.resolve(hit)
  let p = inflight.get(key)
  if (!p) {
    p = compileTypst(api, source, theme)
      .then((out) => {
        typstCache().set(key, out)
        return out
      })
      .finally(() => inflight.delete(key))
    inflight.set(key, p)
  }
  return p
}

type Result = { out: CompileOutput; error?: undefined } | { out?: undefined; error: string }

/** The compile of a closed fence under the current theme; `null` while it runs (or while the fence streams). */
function useCompile(source: string, incomplete: boolean): Result | null {
  const api = useConnection((s) => s.api)
  const theme = useTypstTheme()
  const key = `${themeKey(theme)}\n${source}`
  const [state, setState] = useState<{ key: string; result: Result } | null>(() => {
    const out = typstCache().get(key)
    return out ? { key, result: { out } } : null
  })
  useEffect(() => {
    if (incomplete) return
    if (!api) {
      setState({ key, result: { error: 'not connected to an engine' } })
      return
    }
    let live = true
    compileCached(api, source, theme).then(
      (out) => live && setState({ key, result: { out } }),
      (e: unknown) => live && setState({ key, result: { error: e instanceof Error ? e.message : String(e) } }),
    )
    return () => {
      live = false
    }
  }, [api, key, incomplete])
  return state?.key === key ? state.result : null
}

/** A diagnostic as `line:col message` (`file:line:col` outside the fence's own source). */
const located = (d: Diag): string => `${d.file ? `${d.file}:` : ''}${d.line}:${d.col} ${d.message}`

/** The compile failed: the first error, its hints, and the source with that line marked behind a toggle. */
function TypstError({ source, diags, error }: { source: string; diags: Diag[]; error?: string }) {
  const { running, hasLaterAssistant } = useContext(FenceContext)
  const [open, setOpen] = useScopedDisclosure('source')
  const snap = useSnapshot()
  // Warnings (an unknown theme font, say) never explain a failed compile.
  const errors = diags.filter((d) => d.severity === 'error')
  const first = errors[0] ?? diags[0]
  const headline = first ? located(first) : (error ?? 'typst compile failed')
  const marked = first && !first.file ? first.line : 0
  // 164 D3: a channel picture of a broken fence is no picture.
  useEffect(() => {
    snap?.fail(`typst: ${headline}`)
  }, [snap, headline])
  // The reply is still being written or a later one corrects it (250 §4: the agent gets a `<surface_error>`).
  if (running || hasLaterAssistant) return null
  const others = errors.length - 1
  return (
    <div data-streamdown="typst-error" role="group" aria-label="typst error" className="my-2 rounded-lg border border-border bg-layer-1 px-3 py-2 text-xs">
      <div className="flex items-baseline gap-2">
        <span className="shrink-0 font-medium text-fg-tertiary">typst</span>
        <span className="min-w-0 font-mono text-danger wrap-anywhere">{headline}</span>
      </div>
      {first?.hints.map((h, i) => (
        <div key={i} className="mt-1 text-fg-secondary">
          hint: {h}
        </div>
      ))}
      <div className="mt-1 text-fg-tertiary">
        {others > 0 && <span>{`+${others} more · `}</span>}
        <button type="button" className="cursor-pointer underline-offset-2 hover:underline" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? 'hide source' : 'show source'}
        </button>
      </div>
      {open && (
        <pre className="mt-2 max-h-56 overflow-auto rounded-md bg-layer-2 py-2 font-mono text-xs leading-5">
          {source.replace(/\n$/, '').split('\n').map((line, i) => (
            <div key={i} data-marked={i + 1 === marked ? '' : undefined} className={cn('flex px-3', i + 1 === marked && 'bg-danger-bg text-danger')}>
              <span className="mr-3 w-6 shrink-0 text-right text-fg-tertiary select-none">{i + 1}</span>
              <span className="whitespace-pre-wrap wrap-anywhere">{line}</span>
            </div>
          ))}
        </pre>
      )}
    </div>
  )
}

/** The source as written so far, dimmed: a fence still streaming, or one whose compile has not answered yet. */
function Pending({ source, streaming }: { source: string; streaming: boolean }) {
  return (
    <pre
      data-streamdown="typst-pending"
      aria-busy
      className={cn('my-2 overflow-x-auto rounded-lg bg-layer-1 px-3 py-2 font-mono text-xs leading-5 text-fg-secondary', streaming ? 'opacity-60' : 'opacity-40')}
    >
      {source}
    </pre>
  )
}

/**
 * Streamdown custom renderer for ```` ```typst ```` fences (250 §4), also mounted by notes code blocks, boards and deck
 * markdown. Pages render at their typeset size, never wider than the column.
 */
export function TypstFence({ code, isIncomplete }: CustomRendererProps) {
  const result = useCompile(code, isIncomplete)
  let body
  if (isIncomplete || !result) body = <Pending source={code} streaming={isIncomplete} />
  else if (result.error !== undefined || !result.out.ok) body = <TypstError source={code} diags={result.out?.diagnostics ?? []} error={result.error} />
  else
    body = (
      <div data-streamdown="typst-block" className="group/typst relative my-2 flex flex-col items-center gap-2">
        {result.out.pages.map((p) => (
          <div
            key={`${p.index}:${p.hash}`}
            data-typst-page={p.index}
            className="max-w-full [&>svg]:block [&>svg]:h-auto [&>svg]:w-full"
            style={{ width: `${p.widthPt * PX_PER_PT}px` }}
            dangerouslySetInnerHTML={{ __html: sanitizeSvg(p.svg) }}
          />
        ))}
        <CopyButton
          text={code}
          label="Copy typst source"
          title="Copy source"
          className="absolute top-0 right-0 bg-background/80 opacity-0 transition-opacity group-hover/typst:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100"
        />
      </div>
    )
  return <FenceScope code={code}>{body}</FenceScope>
}

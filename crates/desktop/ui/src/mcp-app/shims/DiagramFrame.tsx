// Standalone `DiagramFrame` shim for `ui://theuth/json-render.html` (design 246 §5).
// Replaces `@/components/chat/DiagramFrame` via Vite alias in `vite.mcp-app.config.ts` so every diagram/chart
// component renders inside a zero-egress MCP App iframe with pan/zoom and copy-SVG, without Tauri/RPC/tile hooks.

import { Check, Copy, RotateCcw } from 'lucide-react'
import { type PointerEvent as ReactPointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { useMcpAppHost } from '../context'

export type View = { x: number; y: number; s: number }
export const HOME: View = { x: 0, y: 0, s: 1 }
const MIN = 0.25
const MAX = 8

function zoomAt(view: View, p: { x: number; y: number }, k: number): View {
  const s = Math.min(MAX, Math.max(MIN, view.s * k))
  k = s / view.s
  return { s, x: p.x - (p.x - view.x) * k, y: p.y - (p.y - view.y) * k }
}

type Content = { svg: string; children?: undefined } | { svg?: undefined; children: ReactNode }

export function Surface({
  content,
  view,
  onView,
  fill,
  contentRef,
}: {
  content: Content
  view: View
  onView: (f: (v: View) => View) => void
  fill?: boolean
  contentRef?: React.RefObject<HTMLDivElement | null>
  wheelZoom?: 'always' | 'modifier'
}) {
  const ref = useRef<HTMLDivElement>(null)
  const pointers = useRef(new Map<number, { x: number; y: number }>())
  const lastDown = useRef({ t: 0, x: 0, y: 0 })

  const local = (e: { clientX: number; clientY: number }) => {
    const r = ref.current!.getBoundingClientRect()
    return { x: e.clientX - r.left, y: e.clientY - r.top }
  }

  const centroid = () => {
    const pts = [...pointers.current.values()]
    const c = { x: 0, y: 0, d: 0 }
    for (const p of pts) {
      c.x += p.x / pts.length
      c.y += p.y / pts.length
    }
    if (pts.length === 2) c.d = Math.hypot(pts[0]!.x - pts[1]!.x, pts[0]!.y - pts[1]!.y)
    return c
  }

  useEffect(() => {
    const el = ref.current
    if (!el) return
    const wheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return
      e.preventDefault()
      const dy = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaY
      onView((v) => zoomAt(v, local(e), Math.exp(-dy * 0.0025)))
    }
    const touch = (e: TouchEvent) => e.touches.length > 1 && e.preventDefault()
    el.addEventListener('wheel', wheel, { passive: false })
    el.addEventListener('touchmove', touch, { passive: false })
    return () => {
      el.removeEventListener('wheel', wheel)
      el.removeEventListener('touchmove', touch)
    }
  }, [onView])

  const down = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    e.currentTarget.setPointerCapture(e.pointerId)
    const p = local(e)
    pointers.current.set(e.pointerId, p)
    const prev = lastDown.current
    lastDown.current = pointers.current.size === 1 ? { t: e.timeStamp, ...p } : { t: 0, x: 0, y: 0 }
    if (e.timeStamp - prev.t < 350 && Math.hypot(p.x - prev.x, p.y - prev.y) < 24) onView(() => HOME)
  }

  const move = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!pointers.current.has(e.pointerId)) return
    const before = centroid()
    pointers.current.set(e.pointerId, local(e))
    const after = centroid()
    const k = before.d > 0 && after.d > 0 ? after.d / before.d : 1
    onView((v) => zoomAt({ ...v, x: v.x + after.x - before.x, y: v.y + after.y - before.y }, after, k))
  }

  const up = (e: ReactPointerEvent<HTMLDivElement>) => pointers.current.delete(e.pointerId)

  const className = cn('flex w-full items-center justify-center [&_svg]:max-w-full', fill ? 'h-full [&_svg]:h-full [&_svg]:w-full' : 'p-2')
  const style = { transform: `translate(${view.x}px, ${view.y}px) scale(${view.s})`, transformOrigin: '0 0' }

  return (
    <div
      ref={ref}
      role="application"
      aria-label="Diagram; drag to pan, Ctrl/Cmd+scroll or pinch to zoom, double-click to reset"
      className={cn('relative cursor-grab overflow-hidden select-none active:cursor-grabbing', fill ? 'h-full' : 'min-h-28')}
      style={{ touchAction: 'none' }}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={up}
      onPointerCancel={up}
      onLostPointerCapture={up}
    >
      {content.svg !== undefined ? (
        <div ref={contentRef} className={className} style={style} dangerouslySetInnerHTML={{ __html: content.svg }} />
      ) : (
        <div ref={contentRef} className={className} style={style}>
          {content.children}
        </div>
      )}
    </div>
  )
}

export function DiagramFrame({
  svg,
  children,
  label,
  title,
  kind,
  fill,
}: {
  svg?: string | null
  background?: string
  children?: ReactNode
  name: string
  label: string
  title?: string
  kind: string
  fill?: boolean
}) {
  const [view, setView] = useState(HOME)
  const [copied, setCopied] = useState(false)
  const inline = useRef<HTMLDivElement>(null)
  const { copyText } = useMcpAppHost()
  const content: Content | null = svg ? { svg } : children ? { children } : null
  const isMoved = view.x !== 0 || view.y !== 0 || view.s !== 1

  const handleCopySvg = () => {
    const markup = svg ?? inline.current?.querySelector('svg')?.outerHTML ?? ''
    if (!markup) return
    void copyText(markup).then((ok) => {
      if (!ok) return
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    })
  }

  return (
    <div
      className={cn('group relative', fill ? 'flex h-full flex-col rounded-xl border bg-layer-1 p-2' : 'my-2')}
      data-streamdown={kind}
      title={title}
    >
      <div className="flex h-7 items-center justify-between font-mono text-xs text-fg-tertiary">
        <span>{label}</span>
        {content && (
          <div className="flex items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
            {isMoved && (
              <Button variant="ghost" size="icon-xs" aria-label="Reset view" title="Reset view" onClick={() => setView(HOME)}>
                <RotateCcw className="size-3.5" />
              </Button>
            )}
            <Button variant="ghost" size="icon-xs" aria-label="Copy SVG" title="Copy SVG" onClick={handleCopySvg}>
              {copied ? <Check className="size-3.5 text-success" /> : <Copy className="size-3.5" />}
            </Button>
          </div>
        )}
      </div>
      {content ? (
        <Surface content={content} view={view} onView={setView} fill={fill} contentRef={inline} />
      ) : (
        <div className="flex min-h-28 items-center justify-center text-xs text-fg-tertiary">Rendering diagram…</div>
      )}
    </div>
  )
}

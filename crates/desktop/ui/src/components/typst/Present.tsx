// Design 250 §5: present mode for a slide deck (`CompileOutput.slides`). Full viewport (and browser full screen where
// allowed), one page at a time fitted to the viewport and letterboxed with the page's own background. Keys in
// `present-keys.ts`; touch swipe in `present-swipe.ts`; N shows the current slide's presenter notes, T a thumbnail
// strip. Neighbouring pages stay mounted (invisible), so turning a slide never waits on decoding. Esc, or leaving
// browser full screen, exits.
import { GalleryHorizontal, StickyNote, X } from 'lucide-react'
import { type PointerEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { safeInset } from '@/components/ui/safe-chrome'
import type { CompileOutput } from '@/lib/typst-types'
import { cn } from '@/lib/utils'
import { notesFor, pageBackground, pageSrc } from './present-pages'
import { presentAction } from './present-keys'
import { swipeStep } from './present-swipe'

export interface PresentProps {
  output: CompileOutput
  /** Accessible name of the deck. */
  title: string
  /** 0-based page to open on. */
  start?: number
  onExit: () => void
}

const CHROME_BUTTON =
  'inline-flex size-9 items-center justify-center rounded-md bg-black/55 text-white/85 transition-colors hover:bg-black/75 hover:text-white focus-visible:outline-2 focus-visible:outline-white pointer-coarse:size-11'
/** A toggled control: darker and ringed, readable on light and dark slides alike. */
const CHROME_PRESSED = 'bg-black/85 text-white ring-1 ring-white/70'

export function Present({ output, title, start = 0, onExit }: PresentProps) {
  const count = output.pages.length
  const [index, setIndex] = useState(start)
  const [notesOpen, setNotesOpen] = useState(false)
  const [stripOpen, setStripOpen] = useState(false)
  const current = Math.min(Math.max(0, index), Math.max(0, count - 1))
  const rootRef = useRef<HTMLDivElement>(null)
  const swipe = useRef<{ id: number; x: number; y: number } | null>(null)
  const exitRef = useRef(onExit)
  exitRef.current = onExit

  const srcs = useMemo(() => output.pages.map(pageSrc), [output.pages])
  const background = useMemo(() => pageBackground(output.pages[current]?.svg ?? ''), [output.pages, current])
  const notes = notesFor(output, current)

  const go = useCallback((i: number) => setIndex(Math.min(Math.max(0, i), Math.max(0, count - 1))), [count])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Enter/Space on a focused control press it; they do not also turn the slide.
      if ((e.key === 'Enter' || e.key === ' ') && e.target instanceof HTMLButtonElement) return
      const action = presentAction(e, current, count)
      if (!action) return
      e.preventDefault()
      e.stopPropagation()
      if (action.type === 'go') go(action.index)
      else if (action.type === 'exit') exitRef.current()
      else if (action.type === 'notes') setNotesOpen((o) => !o)
      else setStripOpen((o) => !o)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [current, count, go])

  // Full screen where the platform allows it; leaving it (the browser eats Esc to do so) leaves present mode too.
  useEffect(() => {
    const root = rootRef.current
    root?.focus()
    let entered = false
    const onChange = () => {
      if (document.fullscreenElement === root) entered = true
      else if (entered) exitRef.current()
    }
    document.addEventListener('fullscreenchange', onChange)
    if (root && document.fullscreenEnabled && typeof root.requestFullscreen === 'function')
      root.requestFullscreen().catch(() => {})
    return () => {
      document.removeEventListener('fullscreenchange', onChange)
      if (root && document.fullscreenElement === root) document.exitFullscreen().catch(() => {})
    }
  }, [])

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.pointerType === 'mouse' || !e.isPrimary) return
    swipe.current = { id: e.pointerId, x: e.clientX, y: e.clientY }
  }
  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    const s = swipe.current
    swipe.current = null
    if (!s || s.id !== e.pointerId) return
    const step = swipeStep(e.clientX - s.x, e.clientY - s.y, e.currentTarget.clientWidth)
    if (step) go(current + step)
  }

  return createPortal(
    <div
      ref={rootRef}
      role="dialog"
      aria-modal="true"
      aria-label={`Presenting ${title}`}
      tabIndex={-1}
      className="fixed inset-0 z-[70] flex flex-col outline-none select-none"
      style={{ background }}
      data-present=""
    >
      <div
        className="relative min-h-0 flex-1 touch-none"
        onPointerDown={onPointerDown}
        onPointerUp={onPointerUp}
        onPointerCancel={() => {
          swipe.current = null
        }}
        data-present-stage=""
      >
        {[current - 1, current, current + 1]
          .filter((i) => i >= 0 && i < count && srcs[i])
          .map((i) => (
            <img
              key={output.pages[i]!.hash || i}
              src={srcs[i]}
              alt={i === current ? `Slide ${i + 1} of ${count}` : ''}
              aria-hidden={i === current ? undefined : true}
              draggable={false}
              decoding="async"
              className={cn('absolute inset-0 size-full object-contain', i === current ? 'opacity-100' : 'opacity-0')}
            />
          ))}
        <div
          className="absolute flex gap-1.5"
          style={{ top: safeInset('top', 12), right: safeInset('right', 12) }}
        >
          <button
            type="button"
            className={cn(CHROME_BUTTON, notesOpen && CHROME_PRESSED)}
            aria-pressed={notesOpen}
            aria-label="Presenter notes (N)"
            title="Presenter notes (N)"
            onClick={() => setNotesOpen((o) => !o)}
          >
            <StickyNote className="size-4" />
          </button>
          <button
            type="button"
            className={cn(CHROME_BUTTON, stripOpen && CHROME_PRESSED)}
            aria-pressed={stripOpen}
            aria-label="Thumbnails (T)"
            title="Thumbnails (T)"
            onClick={() => setStripOpen((o) => !o)}
          >
            <GalleryHorizontal className="size-4" />
          </button>
          <button type="button" className={CHROME_BUTTON} aria-label="Exit (Esc)" title="Exit (Esc)" onClick={() => exitRef.current()}>
            <X className="size-4" />
          </button>
        </div>
        <div
          className="pointer-events-none absolute rounded-md bg-black/55 px-2 py-0.5 text-xs text-white tabular-nums"
          style={{ bottom: safeInset('bottom', 12), right: safeInset('right', 12) }}
          aria-live="polite"
          data-present-counter=""
        >
          {current + 1} / {count}
        </div>
      </div>
      {stripOpen && (
        <div
          className="flex shrink-0 gap-2 overflow-x-auto bg-black/80 p-2"
          style={{ paddingLeft: safeInset('left', 8), paddingRight: safeInset('right', 8) }}
          data-present-strip=""
        >
          {output.pages.map((p, i) => (
            <button
              key={p.hash || i}
              type="button"
              aria-label={`Slide ${i + 1}`}
              aria-current={i === current ? 'true' : undefined}
              onClick={() => go(i)}
              ref={i === current ? (el) => el?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' }) : undefined}
              className={cn(
                'h-16 shrink-0 overflow-hidden rounded-sm ring-2 ring-transparent transition-opacity',
                i === current ? 'ring-white' : 'opacity-60 hover:opacity-100',
              )}
              style={{ aspectRatio: `${p.widthPt} / ${p.heightPt}` }}
            >
              {srcs[i] && <img src={srcs[i]} alt="" draggable={false} loading="lazy" className="size-full object-contain" />}
            </button>
          ))}
        </div>
      )}
      {notesOpen && (
        <aside
          aria-label="Presenter notes"
          className="max-h-[38%] shrink-0 overflow-y-auto border-t border-white/10 bg-neutral-950 px-6 pt-3 text-neutral-100"
          style={{ paddingBottom: safeInset('bottom', 16), paddingLeft: safeInset('left', 24), paddingRight: safeInset('right', 24) }}
          data-present-notes=""
        >
          <div className="mb-1.5 text-xs font-medium tracking-wide text-neutral-400 uppercase">Notes · slide {current + 1}</div>
          {notes.length ? (
            notes.map((n, i) => (
              <p key={i} className="mb-2 text-lg leading-relaxed whitespace-pre-wrap">
                {n}
              </p>
            ))
          ) : (
            <p className="text-base text-neutral-500">No notes for this slide.</p>
          )}
        </aside>
      )}
    </div>,
    document.body,
  )
}

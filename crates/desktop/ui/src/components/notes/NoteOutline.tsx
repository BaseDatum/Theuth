import { FRAGMENT } from '@theuth/documents/schema'
import { X } from 'lucide-react'
import { type KeyboardEvent, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import * as Y from 'yjs'
import {
  type NoteStats,
  formatCharCount,
  formatReadingTime,
  formatWordCount,
  statsFromFragment,
  xmlTextPlain,
} from '@/components/notes/NoteStats'
import type { EngineProvider } from '@/lib/doc/provider'
import { cn } from '@/lib/utils'

/** Minimum heading count required before showing the outline rail automatically. */
export const OUTLINE_MIN_HEADINGS = 2
/** `localStorage` key storing the user's outline rail open/closed preference. */
export const OUTLINE_STORAGE_KEY = 'theuth:note-outline-open'
/** Viewport width below which the outline rail auto-hides to keep the paper spacious. */
const OUTLINE_WIDE_QUERY = '(min-width: 1024px)'
/** Existing pulse animation class in `styles.css` (shared with citation jump). */
const PULSE_CLASS = 'theuth-cite-pulse'
const PULSE_DURATION_MS = 1500
const STATS_THROTTLE_MS = 120

export type OutlineLevel = 1 | 2 | 3 | 4 | 5 | 6

export type OutlineHeading = {
  readonly id: string
  readonly level: OutlineLevel
  readonly text: string
}

const EMPTY_HEADINGS: readonly OutlineHeading[] = Object.freeze([])
const EMPTY_STATS: NoteStats = Object.freeze({ words: 0, characters: 0, charactersNoSpaces: 0, readingMinutes: 0 })

function clampLevel(raw: unknown): OutlineLevel {
  const n = typeof raw === 'number' ? raw : Number(raw)
  if (!Number.isFinite(n)) return 1
  if (n <= 1) return 1
  if (n >= 6) return 6
  return Math.trunc(n) as OutlineLevel
}

function collectPlainText(el: Y.XmlElement): string {
  let out = ''
  for (let i = 0; i < el.length; i++) {
    const child = el.get(i)
    if (child instanceof Y.XmlText) out += xmlTextPlain(child)
    else if (child instanceof Y.XmlElement) out += collectPlainText(child)
  }
  return out
}

/**
 * Extract all non-empty headings (H1–H6) in document order directly from a BlockNote `Y.XmlFragment`.
 * Preserves each block's stable `blockContainer` id so the rail can scroll to and observe `.bn-block[data-id]`.
 */
export function extractHeadings(fragment: Y.XmlFragment): OutlineHeading[] {
  if (fragment.length === 0) return []
  const out: OutlineHeading[] = []
  const walk = (container: Y.XmlFragment | Y.XmlElement) => {
    for (let i = 0; i < container.length; i++) {
      const child = container.get(i)
      if (!(child instanceof Y.XmlElement)) continue
      if (child.nodeName === 'blockContainer') {
        const rawId = child.getAttribute('id')
        const id = typeof rawId === 'string' ? rawId : ''
        for (let j = 0; j < child.length; j++) {
          const inner = child.get(j)
          if (!(inner instanceof Y.XmlElement)) continue
          if (inner.nodeName === 'heading' && id) {
            const text = collectPlainText(inner).trim()
            if (text.length > 0) {
              out.push({ id, level: clampLevel(inner.getAttribute('level')), text })
            }
          } else if (inner.nodeName === 'blockGroup') {
            walk(inner)
          }
        }
      } else {
        walk(child)
      }
    }
  }
  walk(fragment)
  return out
}

/** Shallow equality for heading lists so paragraph edits never trigger outline re-renders. */
export function headingsEqual(a: readonly OutlineHeading[], b: readonly OutlineHeading[]): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!
    const y = b[i]!
    if (x.id !== y.id || x.level !== y.level || x.text !== y.text) return false
  }
  return true
}

/**
 * Relative indentation depth for a heading level: H1–H3 normalize against the shallowest heading
 * (capped at level 3) so notes starting at H2 don't sit shifted right, while H4–H6 stay clearly indented.
 */
export function headingDepth(level: OutlineLevel, minLevel: OutlineLevel): number {
  const base = Math.min(minLevel, 3)
  return Math.max(0, level - base)
}

/**
 * Choose which heading is currently active given the set of headings intersecting the observer band
 * and each heading's top offset relative to the scroll container.
 */
export function pickActiveHeading(
  headings: readonly OutlineHeading[],
  visibleIds: ReadonlySet<string>,
  topsById: ReadonlyMap<string, number>,
  thresholdPx = 96,
): string | null {
  if (headings.length === 0) return null
  for (const h of headings) {
    if (visibleIds.has(h.id)) return h.id
  }
  let passed: string | null = null
  for (const h of headings) {
    const top = topsById.get(h.id)
    if (top !== undefined && top <= thresholdPx) passed = h.id
  }
  return passed ?? headings[0]!.id
}

function defaultStorage(): Storage | null {
  try {
    return typeof window !== 'undefined' && typeof window.localStorage?.getItem === 'function' ? window.localStorage : null
  } catch {
    return null
  }
}

/** Read the persisted outline rail open/closed preference (`true` by default). */
export function readOutlinePref(storage: Pick<Storage, 'getItem'> | null = defaultStorage()): boolean {
  if (!storage) return true
  try {
    const v = storage.getItem(OUTLINE_STORAGE_KEY)
    if (v === 'false' || v === '0') return false
    return true
  } catch {
    return true
  }
}

/** Persist the outline rail open/closed preference. */
export function writeOutlinePref(open: boolean, storage: Pick<Storage, 'setItem'> | null = defaultStorage()): void {
  if (!storage) return
  try {
    storage.setItem(OUTLINE_STORAGE_KEY, open ? 'true' : 'false')
  } catch {
    // Ignore quota / restricted storage errors.
  }
}

/** Live headings from `provider`'s Yjs fragment, re-computed only when headings actually change. */
export function useNoteHeadings(provider: EngineProvider | null): readonly OutlineHeading[] {
  const getFrag = (p: EngineProvider | null) =>
    p?.doc && typeof p.doc.getXmlFragment === 'function' ? p.doc.getXmlFragment(FRAGMENT) : null
  const [headings, setHeadings] = useState<readonly OutlineHeading[]>(() => {
    const frag = getFrag(provider)
    return frag ? extractHeadings(frag) : EMPTY_HEADINGS
  })
  useEffect(() => {
    const fragment = getFrag(provider)
    if (!fragment) {
      setHeadings(EMPTY_HEADINGS)
      return
    }
    const sync = () => {
      const next = extractHeadings(fragment)
      setHeadings((prev) => (headingsEqual(prev, next) ? prev : next))
    }
    sync()
    fragment.observeDeep(sync)
    return () => fragment.unobserveDeep(sync)
  }, [provider])
  return headings
}

/** Live word/character/reading-time stats from `provider`'s Yjs fragment (throttled during fast typing). */
export function useNoteStats(provider: EngineProvider | null): NoteStats {
  const getFrag = (p: EngineProvider | null) =>
    p?.doc && typeof p.doc.getXmlFragment === 'function' ? p.doc.getXmlFragment(FRAGMENT) : null
  const [stats, setStats] = useState<NoteStats>(() => {
    const frag = getFrag(provider)
    return frag ? statsFromFragment(frag) : EMPTY_STATS
  })
  useEffect(() => {
    const fragment = getFrag(provider)
    if (!fragment) {
      setStats(EMPTY_STATS)
      return
    }
    let timer: ReturnType<typeof setTimeout> | undefined
    const compute = () => {
      timer = undefined
      const next = statsFromFragment(fragment)
      setStats((prev) =>
        prev.words === next.words &&
        prev.characters === next.characters &&
        prev.charactersNoSpaces === next.charactersNoSpaces &&
        prev.readingMinutes === next.readingMinutes
          ? prev
          : next,
      )
    }
    compute()
    const onChange = () => {
      if (timer !== undefined) return
      timer = setTimeout(compute, STATS_THROTTLE_MS)
    }
    fragment.observeDeep(onChange)
    return () => {
      fragment.unobserveDeep(onChange)
      if (timer !== undefined) clearTimeout(timer)
    }
  }, [provider])
  return stats
}

const subscribeWide = (cb: () => void) => {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return () => {}
  const mql = window.matchMedia(OUTLINE_WIDE_QUERY)
  mql.addEventListener('change', cb)
  return () => mql.removeEventListener('change', cb)
}

const getWideSnapshot = () =>
  typeof window === 'undefined' || typeof window.matchMedia !== 'function' ? true : window.matchMedia(OUTLINE_WIDE_QUERY).matches

/** Whether the viewport is wide enough (`>= 1024px`) to host the outline rail beside the paper. */
export function useOutlineWide(): boolean {
  return useSyncExternalStore(subscribeWide, getWideSnapshot, () => true)
}

/** Persisted open/closed state for the note outline rail. */
export function useOutlinePreference(): [boolean, (next: boolean | ((prev: boolean) => boolean)) => void] {
  const [open, setOpenState] = useState<boolean>(() => readOutlinePref())
  const setOpen = useCallback((next: boolean | ((prev: boolean) => boolean)) => {
    setOpenState((prev) => {
      const value = typeof next === 'function' ? next(prev) : next
      writeOutlinePref(value)
      return value
    })
  }, [])
  return [open, setOpen]
}

function findHeadingElement(id: string, docId?: string): HTMLElement | null {
  if (typeof document === 'undefined') return null
  const escaped = typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(id) : id.replace(/"/g, '\\"')
  const selector = `.bn-block[data-id="${escaped}"]`
  if (docId) {
    const escapedDoc = typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(docId) : docId.replace(/"/g, '\\"')
    const scoped = document.querySelector(`[data-doc="${escapedDoc}"] ${selector}`)
    if (scoped instanceof HTMLElement) return scoped
  }
  const found = document.querySelector(selector)
  return found instanceof HTMLElement ? found : null
}

function findScrollRoot(docId?: string): HTMLElement | null {
  if (typeof document === 'undefined') return null
  if (docId) {
    const escapedDoc = typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(docId) : docId.replace(/"/g, '\\"')
    const scoped = document.querySelector(`[data-doc="${escapedDoc}"] .bn-container`)
    if (scoped instanceof HTMLElement) return scoped
  }
  const found = document.querySelector('.bn-container')
  return found instanceof HTMLElement ? found : null
}

export type NoteOutlineProps = {
  /** Current document id, used to scope DOM queries when multiple notes are open in split panes. */
  docId?: string
  /** Live headings extracted from the document. */
  headings: readonly OutlineHeading[]
  /** Optional live document stats rendered subtly at the bottom of the rail. */
  stats?: NoteStats
  /** Optional collapse handler for the rail's close button. */
  onClose?: () => void
  className?: string
}

/**
 * Collapsible document outline rail (`.note-outline`) showing live H1–H6 headings with active-section
 * tracking via `IntersectionObserver`, smooth scroll-and-highlight on click, full keyboard navigation,
 * and subtle word/character/reading-time stats anchored at the foot of the rail.
 */
export function NoteOutline({ docId, headings, stats, onClose, className }: NoteOutlineProps) {
  const [activeId, setActiveId] = useState<string | null>(() => headings[0]?.id ?? null)
  const listRef = useRef<HTMLOListElement>(null)
  const pulseRef = useRef<{ el: HTMLElement | null; timer: ReturnType<typeof setTimeout> | undefined }>({ el: null, timer: undefined })
  const clickLockUntil = useRef<number>(0)

  const minLevel = useMemo<OutlineLevel>(() => {
    let min: OutlineLevel = 6
    for (const h of headings) if (h.level < min) min = h.level
    return headings.length > 0 ? min : 1
  }, [headings])

  // Clean up any active highlight timer on unmount.
  useEffect(() => {
    return () => {
      if (pulseRef.current.timer !== undefined) clearTimeout(pulseRef.current.timer)
      pulseRef.current.el?.classList.remove(PULSE_CLASS)
    }
  }, [])

  // Track the active heading in view using IntersectionObserver, with a short retry while BlockNote mounts.
  useEffect(() => {
    if (headings.length === 0) {
      setActiveId(null)
      return
    }
    if (typeof window === 'undefined' || typeof IntersectionObserver === 'undefined') {
      setActiveId((prev) => (prev && headings.some((h) => h.id === prev) ? prev : headings[0]!.id))
      return
    }

    let observer: IntersectionObserver | null = null
    let retryTimer: ReturnType<typeof setTimeout> | undefined
    let disposed = false
    const visible = new Set<string>()
    const elToId = new Map<Element, string>()

    const recompute = (root: HTMLElement | null) => {
      if (Date.now() < clickLockUntil.current) return
      const rootTop = root ? root.getBoundingClientRect().top : 0
      const tops = new Map<string, number>()
      for (const [el, id] of elToId) {
        tops.set(id, el.getBoundingClientRect().top - rootTop)
      }
      const next = pickActiveHeading(headings, visible, tops)
      setActiveId(next)
    }

    const attach = (triesLeft: number) => {
      if (disposed) return
      const root = findScrollRoot(docId)
      const pairs: Array<[HTMLElement, string]> = []
      for (const h of headings) {
        const el = findHeadingElement(h.id, docId)
        if (el) pairs.push([el, h.id])
      }
      if (pairs.length === 0 && triesLeft > 0) {
        retryTimer = setTimeout(() => attach(triesLeft - 1), 150)
        return
      }
      elToId.clear()
      visible.clear()
      for (const [el, id] of pairs) elToId.set(el, id)

      observer = new IntersectionObserver(
        (entries) => {
          for (const entry of entries) {
            const id = elToId.get(entry.target)
            if (!id) continue
            if (entry.isIntersecting) visible.add(id)
            else visible.delete(id)
          }
          recompute(root)
        },
        {
          root: root ?? null,
          rootMargin: '0px 0px -70% 0px',
          threshold: [0, 1],
        },
      )
      for (const [el] of pairs) observer.observe(el)
      recompute(root)
    }

    attach(10)

    return () => {
      disposed = true
      if (retryTimer !== undefined) clearTimeout(retryTimer)
      observer?.disconnect()
    }
  }, [docId, headings])

  const jumpTo = useCallback(
    (id: string) => {
      setActiveId(id)
      clickLockUntil.current = Date.now() + 500
      const el = findHeadingElement(id, docId)
      if (!el) return
      const reduced = typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches
      el.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'start' })

      // Restart the brief highlight pulse cleanly.
      if (pulseRef.current.timer !== undefined) clearTimeout(pulseRef.current.timer)
      pulseRef.current.el?.classList.remove(PULSE_CLASS)
      el.classList.remove(PULSE_CLASS)
      // Trigger reflow when re-clicking the same heading so the CSS keyframe replays.
      void el.offsetWidth
      el.classList.add(PULSE_CLASS)
      pulseRef.current = {
        el,
        timer: setTimeout(() => {
          el.classList.remove(PULSE_CLASS)
          if (pulseRef.current.el === el) pulseRef.current = { el: null, timer: undefined }
        }, PULSE_DURATION_MS),
      }
    },
    [docId],
  )

  const onListKeyDown = useCallback((e: KeyboardEvent<HTMLOListElement>) => {
    const buttons = listRef.current ? Array.from(listRef.current.querySelectorAll<HTMLButtonElement>('button[data-outline-item]')) : []
    if (buttons.length === 0) return
    const idx = buttons.indexOf(document.activeElement as HTMLButtonElement)
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      buttons[(idx + 1 + buttons.length) % buttons.length]?.focus()
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      buttons[(idx - 1 + buttons.length) % buttons.length]?.focus()
    } else if (e.key === 'Home') {
      e.preventDefault()
      buttons[0]?.focus()
    } else if (e.key === 'End') {
      e.preventDefault()
      buttons[buttons.length - 1]?.focus()
    }
  }, [])

  if (headings.length < OUTLINE_MIN_HEADINGS) return null

  return (
    <nav className={cn('note-outline flex h-full min-h-0 flex-col select-none', className)} aria-label="Document outline">
      <div className="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3">
        <span className="flex items-center gap-1.5 text-[11px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">
          Outline
          <span className="rounded bg-layer-2/70 px-1 py-0.5 font-mono text-[10px] font-normal tracking-normal text-fg-tertiary tabular-nums">
            {headings.length}
          </span>
        </span>
        {onClose && (
          <button
            type="button"
            aria-label="Hide outline"
            title="Hide outline"
            onClick={onClose}
            className="flex size-6 items-center justify-center rounded-md text-fg-tertiary transition-colors duration-150 hover:bg-layer-2 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <X className="size-3.5" aria-hidden />
          </button>
        )}
      </div>
      <ol ref={listRef} onKeyDown={onListKeyDown} className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 py-2">
        {headings.map((h) => {
          const depth = headingDepth(h.level, minLevel)
          const active = h.id === activeId
          return (
            <li key={h.id} data-level={h.level}>
              <button
                type="button"
                data-outline-item=""
                data-active={active || undefined}
                aria-current={active ? 'location' : undefined}
                title={h.text}
                onClick={() => jumpTo(h.id)}
                style={{ paddingLeft: `${10 + depth * 12}px` }}
                className={cn(
                  'group flex w-full items-center rounded-r-md border-l-2 py-1 pr-2 text-left leading-snug transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                  h.level === 1
                    ? 'text-[13px] font-medium'
                    : h.level === 2
                      ? 'text-[12.5px]'
                      : h.level === 3
                        ? 'text-xs'
                        : 'text-[11.5px]',
                  active
                    ? 'border-fg-accent bg-layer-2/70 font-medium text-foreground'
                    : h.level >= 4
                      ? 'border-transparent text-fg-tertiary hover:border-border-strong hover:bg-layer-2/40 hover:text-foreground'
                      : 'border-transparent text-fg-secondary hover:border-border-strong hover:bg-layer-2/40 hover:text-foreground',
                )}
              >
                <span className="truncate">{h.text}</span>
              </button>
            </li>
          )
        })}
      </ol>
      {stats && (
        <div
          className="shrink-0 border-t border-border-subtle px-3 py-2.5 text-[11px] leading-relaxed text-fg-tertiary tabular-nums"
          title={`${formatWordCount(stats.words)} · ${formatCharCount(stats.characters)} (${formatCharCount(stats.charactersNoSpaces)} excluding spaces)${stats.words > 0 ? ` · ${formatReadingTime(stats.readingMinutes)}` : ''}`}
        >
          <div className="flex items-center justify-between gap-2">
            <span>{formatWordCount(stats.words)}</span>
            {stats.words > 0 && <span>{formatReadingTime(stats.readingMinutes)}</span>}
          </div>
          <div className="text-[10.5px] text-fg-tertiary/80">{formatCharCount(stats.characters)}</div>
        </div>
      )}
    </nav>
  )
}

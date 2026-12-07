import { createElement, useEffect, useState, type CSSProperties, type ElementType, type HTMLAttributes, type ReactNode, type Ref } from 'react'
import { cn } from 'cn'
import { safeAreaTopPx } from '@/components/ui/touch-rows'

/**
 * Safe chrome (87b3). On an iPhone a full-screen view runs under the status bar (clock, battery), the notch or Dynamic
 * Island, the landscape side insets and the home indicator. The rule for every such view: backgrounds and media may
 * extend edge to edge, but every control and header row sits inside the insets, in thumb reach.
 *
 * The mechanism is the one the shell already has: `--safe-top|right|bottom|left` (`styles.css`: `env(safe-area-inset-*)`,
 * with the bottom one zeroed while the keyboard is up). `env()` is 0 on desktop and web shells, so on those every value
 * below computes to the caller's own padding: the primitive is a no-op there.
 *
 * - `SafeChrome`: a div padded by the insets. Put it on, or around, the element that carries the controls.
 * - `MobileScreen`: a full-viewport screen. Its background layer runs edge to edge; its content layer is a `SafeChrome`.
 * - `safeChromeStyle` / `safeChromeClass`: the same padding for Radix content elements (`SheetContent`, `DialogContent`)
 *   that cannot take an extra div. Use the style form wherever callers pass padding classes: `cn` (tailwind-merge) lets a
 *   later `p-0` swallow an earlier `pt-[var(--safe-top)]`, which is how the transcript sheet got under the status bar.
 */
export type SafeEdge = 'top' | 'right' | 'bottom' | 'left'
export const SAFE_EDGES: readonly SafeEdge[] = ['top', 'right', 'bottom', 'left']

const CLASS: Record<SafeEdge, string> = {
  top: 'pt-[var(--safe-top)]',
  right: 'pr-[var(--safe-right)]',
  bottom: 'pb-[var(--safe-bottom)]',
  left: 'pl-[var(--safe-left)]',
}

const PROPERTY = {
  top: 'paddingTop',
  right: 'paddingRight',
  bottom: 'paddingBottom',
  left: 'paddingLeft',
} as const

/** `calc(var(--safe-<edge>) + <base>px)`: an offset that clears the inset by `base` px. 0 insets give `base`. */
export function safeInset(edge: SafeEdge, base = 0): string {
  return `calc(var(--safe-${edge}, 0px) + ${base}px)`
}

/**
 * The padding classes for `edges`, for an element whose own className never sets padding on those edges.
 * Anywhere callers can add `p-*`, use `safeChromeStyle` instead.
 */
export function safeChromeClass(edges: readonly SafeEdge[] = SAFE_EDGES): string {
  return SAFE_EDGES.filter((e) => edges.includes(e))
    .map((e) => CLASS[e])
    .join(' ')
}

const SPACING = 'var(--spacing, 0.25rem)'

/** One padding-bearing class token, base variant only (`sm:p-6` is ignored: insets apply at every width). */
function callerPadding(className: string | undefined, edge: SafeEdge): { value: string | null; fromInset: boolean } {
  if (!className) return { value: null, fromInset: false }
  const axis = edge === 'top' || edge === 'bottom' ? 'y' : 'x'
  const re = new RegExp(`^p(?:${axis}|${edge[0]})?-(.+)$`)
  let value: string | null = null
  for (const token of className.split(/\s+/)) {
    if (!token || token.includes(':')) continue
    const m = re.exec(token)
    if (!m) continue
    const v = m[1]!
    if (v.includes(`--safe-${edge}`)) return { value: null, fromInset: true }
    if (/^\d+(\.\d+)?$/.test(v)) value = Number(v) === 0 ? '0px' : `${SPACING} * ${v}`
    else if (v === 'px') value = '1px'
    else if (v.startsWith('[') && v.endsWith(']')) {
      // Tailwind's arbitrary value: `_` is a space, and calc operators take theirs on the way into CSS.
      value = v.slice(1, -1).replace(/_/g, ' ').replace(/([^\s(,])([+*/])/g, '$1 $2').replace(/([+*/])([^\s)])/g, '$1 $2')
    } else if (v.startsWith('(--')) value = `var(${v.slice(1, -1)})`
  }
  return { value, fromInset: false }
}

export type SafeChromeStyleOptions = {
  /** Where an edge reads its inset from: `var(--safe-<edge>)` unless the surface zeroes it (a panel flush to one side). */
  refs?: Partial<Record<SafeEdge, string>>
}

/**
 * `style` with `padding-<edge>` composed from the caller's own padding classes and the inset, for each of `edges`:
 * `p-0` gives `var(--safe-top)`, `pt-4` gives `calc(var(--spacing) * 4 + var(--safe-top))`. An edge the caller already
 * builds from `--safe-<edge>` (a hand-rolled `pt-[var(--safe-top)]`), or sets inline, is left alone: no double padding.
 * Inline wins over classes, so the inset survives any `p-*` the caller passes.
 */
export function safeChromeStyle(
  className: string | undefined,
  style: CSSProperties | undefined,
  edges: readonly SafeEdge[] = SAFE_EDGES,
  options: SafeChromeStyleOptions = {},
): CSSProperties | undefined {
  let out: CSSProperties | undefined
  for (const edge of SAFE_EDGES) {
    if (!edges.includes(edge)) continue
    const ref = options.refs?.[edge] ?? `var(--safe-${edge})`
    const inline = style?.[PROPERTY[edge]]
    let next: string
    if (inline !== undefined) {
      const raw = typeof inline === 'number' ? `${inline}px` : inline
      if (raw.includes(`--safe-${edge}`) || (options.refs?.[edge] && raw.includes(options.refs[edge]!))) continue
      next = `calc(${raw} + ${ref})`
    } else {
      const caller = callerPadding(className, edge)
      if (caller.fromInset) continue
      next = caller.value === null || caller.value === '0px' ? ref : `calc(${caller.value} + ${ref})`
    }
    out = { ...(out ?? style), [PROPERTY[edge]]: next }
  }
  return out ?? style
}

/** Whether a class list anchors the element to the top of the viewport and gives it the viewport's height: a side/bottom sheet or dialog that covers the screen. */
export function coversTopEdge(className: string | undefined): boolean {
  return (className ?? '')
    .split(/\s+/)
    .some((t) => /^(top-0|inset-0|inset-y-0|h-screen|h-dvh|h-svh|h-lvh|h-band|h-\[100d?vh\]|h-\[var\(--visible-band(?:,100dvh)?\)\])$/.test(t))
}

export type SafeChromeProps = Omit<HTMLAttributes<HTMLElement>, 'children'> & {
  /** Edges to pad. Default: all four. */
  edges?: readonly SafeEdge[]
  /** The element to render. Default `div`. */
  as?: ElementType
  ref?: Ref<HTMLElement>
  children?: ReactNode
}

/**
 * A wrapper padded by the insets (`edges`, default all). A no-op where the insets are 0px. Always `data-safe-chrome`,
 * which tests and the guard read. Padding is composed with the caller's own `p-*`, never replaced by it.
 */
export function SafeChrome({ edges = SAFE_EDGES, as = 'div', className, style, children, ...rest }: SafeChromeProps) {
  return createElement(
    as,
    {
      ...rest,
      'data-safe-chrome': SAFE_EDGES.filter((e) => edges.includes(e)).join(' '),
      className,
      style: safeChromeStyle(className, style, edges),
    },
    children,
  )
}

export type MobileScreenProps = Omit<HTMLAttributes<HTMLDivElement>, 'children'> & {
  /** Edges the content layer keeps clear. Default: all four. */
  edges?: readonly SafeEdge[]
  /** The edge-to-edge layer: a colour class, or pass `background` for media. It runs under the status bar and the home indicator. */
  backgroundClassName?: string
  /** Media or art for the background layer (an image, a video, a canvas). It is never padded. */
  background?: ReactNode
  /** Classes for the content layer (`SafeChrome`): layout of the header row and body. Default `flex min-h-0 flex-1 flex-col`. */
  contentClassName?: string
  children?: ReactNode
}

/**
 * A full-viewport screen for a phone: `fixed inset-0` (override with `absolute`, `relative`, a z-index, `h-band`...),
 * a background layer that runs edge to edge, and a `SafeChrome` content layer holding the controls, so the header sits
 * below the clock and the battery, the footer above the home indicator, and the sides inside the landscape insets.
 */
export function MobileScreen({
  edges = SAFE_EDGES,
  backgroundClassName = 'bg-background',
  background,
  contentClassName = 'flex min-h-0 flex-1 flex-col',
  className,
  children,
  ...rest
}: MobileScreenProps) {
  return (
    <div data-mobile-screen="" {...rest} className={cn('fixed inset-0 z-40 flex flex-col', className)}>
      <div data-safe-chrome-background="" aria-hidden={background ? undefined : true} className={cn('absolute inset-0', backgroundClassName)}>
        {background}
      </div>
      <SafeChrome edges={edges} className={cn('relative', contentClassName)}>
        {children}
      </SafeChrome>
    </div>
  )
}

export type SafeInsets = Record<SafeEdge, number>
const ZERO: SafeInsets = { top: 0, right: 0, bottom: 0, left: 0 }

/** The insets in px, as the CSS sees them: top through `safeAreaTopPx` (the status bar), the others from `--safe-*` (so the keyboard zeroes the bottom). */
function readInsets(): SafeInsets {
  if (typeof document === 'undefined') return ZERO
  const probe = document.createElement('div')
  probe.style.cssText =
    'position:fixed;top:0;left:0;width:0;height:0;visibility:hidden;pointer-events:none;padding:0 var(--safe-right,0px) var(--safe-bottom,0px) var(--safe-left,0px)'
  document.body.append(probe)
  const cs = getComputedStyle(probe)
  const px = (v: string) => Number.parseFloat(v) || 0
  const insets = { top: safeAreaTopPx(), right: px(cs.paddingRight), bottom: px(cs.paddingBottom), left: px(cs.paddingLeft) }
  probe.remove()
  return insets
}

/** The safe-area insets in px, re-read on resize, orientation change and keyboard (visual viewport) changes. All 0 off iOS. */
export function useSafeInsets(): SafeInsets {
  const [insets, setInsets] = useState<SafeInsets>(readInsets)
  useEffect(() => {
    const update = () =>
      setInsets((prev) => {
        const next = readInsets()
        return SAFE_EDGES.every((e) => prev[e] === next[e]) ? prev : next
      })
    update()
    window.addEventListener('resize', update)
    window.addEventListener('orientationchange', update)
    window.visualViewport?.addEventListener('resize', update)
    return () => {
      window.removeEventListener('resize', update)
      window.removeEventListener('orientationchange', update)
      window.visualViewport?.removeEventListener('resize', update)
    }
  }, [])
  return insets
}

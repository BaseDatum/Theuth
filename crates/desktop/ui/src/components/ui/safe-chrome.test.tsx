import '../settings/test-dom'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { clearancePx, DESKTOP, PHONE_LANDSCAPE, PHONE_PORTRAIT, setInsets, type Edge } from './safe-chrome-contract'
import { coversTopEdge, MobileScreen, SafeChrome, safeChromeClass, safeChromeStyle, safeInset, useSafeInsets } from './safe-chrome'

vi.mock('@/components/ui/touch-rows', () => ({ safeAreaTopPx: () => 47 }))

let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null
let restore: (() => void) | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  host = root = null
  restore?.()
  restore = null
})

function mount(node: React.ReactNode, insets: Record<Edge, number> = PHONE_PORTRAIT) {
  restore = setInsets(insets)
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => root!.render(node))
  return host
}

const EDGES: Edge[] = ['top', 'right', 'bottom', 'left']

describe('SafeChrome', () => {
  test.each([
    ['portrait', PHONE_PORTRAIT],
    ['landscape', PHONE_LANDSCAPE],
  ] as const)('%s: pads every edge by its inset, on top of the caller padding', (_n, insets) => {
    const el = mount(<SafeChrome className="p-4"><button>x</button></SafeChrome>, insets).querySelector('[data-safe-chrome]')!
    for (const e of EDGES) expect(clearancePx(el, e)).toBe(insets[e] + 16)
  })

  test('p-0 cannot swallow the inset: it is inline style, not a class tailwind-merge can drop', () => {
    const el = mount(<SafeChrome className="p-0" />).querySelector('[data-safe-chrome]')!
    expect(clearancePx(el, 'top')).toBe(47)
    expect(el.getAttribute('style')).toContain('padding-top: var(--safe-top)')
  })

  test('edges limits which sides are padded; the rest keep the caller padding', () => {
    const el = mount(<SafeChrome edges={['left', 'right']} className="px-2 pt-3" />, PHONE_LANDSCAPE).querySelector('[data-safe-chrome]')!
    expect(clearancePx(el, 'left')).toBe(47 + 8)
    expect(clearancePx(el, 'top')).toBe(0)
    expect(el.getAttribute('data-safe-chrome')).toBe('right left')
  })

  test('a caller that already builds an edge from the inset is not padded twice', () => {
    const el = mount(<SafeChrome edges={['top']} className="pt-[calc(var(--safe-top)+8px)]" />).querySelector('[data-safe-chrome]')!
    expect(clearancePx(el, 'top')).toBe(47 + 8)
  })

  test('renders the requested element and keeps its other props', () => {
    const el = mount(<SafeChrome as="header" id="h" className="flex" />).querySelector('header#h')!
    expect(el.hasAttribute('data-safe-chrome')).toBe(true)
  })

  test('desktop: insets of 0px add nothing', () => {
    const el = mount(<SafeChrome className="px-4 pt-2" />, DESKTOP).querySelector('[data-safe-chrome]')!
    expect(clearancePx(el, 'top')).toBe(8) // the caller's own pt-2, nothing more
    for (const e of EDGES) expect(el.getAttribute('style')).toContain(`var(--safe-${e}`)
  })
})

describe('MobileScreen', () => {
  test('the background layer is edge to edge and unpadded; the controls sit in the padded content layer', () => {
    const el = mount(
      <MobileScreen backgroundClassName="bg-black" background={<video data-media />}>
        <header>
          <button>close</button>
        </header>
      </MobileScreen>,
    )
    const bg = el.querySelector('[data-safe-chrome-background]')!
    expect(bg.className).toContain('absolute inset-0')
    expect(bg.getAttribute('style')).toBeNull()
    expect(bg.querySelector('[data-media]')).not.toBeNull()
    const button = el.querySelector('button')!
    for (const e of EDGES) expect(clearancePx(button, e)).toBe(PHONE_PORTRAIT[e])
    // the background is never an ancestor of a control
    expect(bg.contains(button)).toBe(false)
  })

  test('is fixed to the whole viewport by default', () => {
    const el = mount(<MobileScreen />).querySelector('[data-mobile-screen]')!
    expect(el.className).toContain('fixed inset-0')
  })
})

describe('class and style helpers', () => {
  test('safeChromeClass lists the requested edges in a fixed order', () => {
    expect(safeChromeClass()).toBe('pt-[var(--safe-top)] pr-[var(--safe-right)] pb-[var(--safe-bottom)] pl-[var(--safe-left)]')
    expect(safeChromeClass(['left', 'top'])).toBe('pt-[var(--safe-top)] pl-[var(--safe-left)]')
  })

  test('safeInset is the inset plus a base, 0 off iOS', () => {
    expect(safeInset('top', 8)).toBe('calc(var(--safe-top, 0px) + 8px)')
  })

  test('safeChromeStyle composes class and inline padding with the inset', () => {
    expect(safeChromeStyle('pt-4', undefined, ['top'])).toEqual({ paddingTop: 'calc(var(--spacing, 0.25rem) * 4 + var(--safe-top))' })
    expect(safeChromeStyle('p-[1.5rem]', undefined, ['left'])).toEqual({ paddingLeft: 'calc(1.5rem + var(--safe-left))' })
    expect(safeChromeStyle('p-[calc(1rem+2px)]', undefined, ['left'])).toEqual({ paddingLeft: 'calc(calc(1rem + 2px) + var(--safe-left))' })
    expect(safeChromeStyle('sm:p-6', { paddingTop: 10 }, ['top'])).toEqual({ paddingTop: 'calc(10px + var(--safe-top))' })
    expect(safeChromeStyle('p-0', { color: 'red' }, ['top'])).toEqual({ color: 'red', paddingTop: 'var(--safe-top)' })
  })

  test('safeChromeStyle reads an edge from a custom ref (a panel flush to one side)', () => {
    expect(safeChromeStyle('p-0', undefined, ['left'], { refs: { left: 'var(--sc-left, var(--safe-left))' } })).toEqual({
      paddingLeft: 'var(--sc-left, var(--safe-left))',
    })
  })

  test('coversTopEdge: only a class list that pins to the top and fills the screen counts', () => {
    expect(coversTopEdge('top-0 h-band gap-0')).toBe(true)
    expect(coversTopEdge('h-[100dvh] p-2')).toBe(true)
    expect(coversTopEdge('inset-0 w-screen')).toBe(true)
    expect(coversTopEdge('max-h-[85dvh] rounded-t-2xl')).toBe(false)
    expect(coversTopEdge('md:top-0 max-w-sm')).toBe(false)
    expect(coversTopEdge(undefined)).toBe(false)
  })
})

describe('useSafeInsets', () => {
  function Probe({ onRead }: { onRead: (i: ReturnType<typeof useSafeInsets>) => void }) {
    onRead(useSafeInsets())
    return null
  }

  test('top comes from the status-bar probe; the other sides from the --safe-* properties as the CSS resolves them', () => {
    const real = window.getComputedStyle.bind(window)
    vi.spyOn(window, 'getComputedStyle').mockImplementation(
      (el: Element) => ({ ...real(el), paddingRight: '47px', paddingBottom: '34px', paddingLeft: '47px' }) as CSSStyleDeclaration,
    )
    let last: ReturnType<typeof useSafeInsets> | null = null
    mount(<Probe onRead={(i) => (last = i)} />, PHONE_LANDSCAPE)
    expect(last).toEqual({ top: 47, right: 47, bottom: 34, left: 47 })
    vi.restoreAllMocks()
  })

  test('reads all zeros when the page has no insets', () => {
    let last: ReturnType<typeof useSafeInsets> | null = null
    mount(<Probe onRead={(i) => (last = i)} />, DESKTOP)
    expect(last).toMatchObject({ right: 0, bottom: 0, left: 0 })
  })
})

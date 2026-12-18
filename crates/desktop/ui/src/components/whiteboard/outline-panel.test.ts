// Owner request: on desktop and iPad (≥ 768 px) the outline is a side panel docked at the whiteboard's left, beside a
// live canvas (not a full view over a hidden one): a row selects its item on the canvas and brings it into view, the
// pointer on a row highlights it there, and the canvas selection is marked in the panel. Phones keep the full view.
import '../settings/test-dom'
import { QueryClientProvider, QueryClient } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as Y from 'yjs'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { readBoard } from './canvas/model'
import { addCard } from './canvas/ops'
import { OUTLINE_WIDTH_STORAGE_KEY } from './outline-layout'
import { WhiteboardShell } from './WhiteboardView'

const rpc = vi.hoisted(() => ({ api: {} as Record<string, unknown> }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => rpc.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => () => undefined, useRouterState: () => '/' }))

window.HTMLElement.prototype.scrollIntoView = () => {}
Element.prototype.setPointerCapture ??= () => {}

let root: Root
let el: HTMLDivElement
let phone = false
const MATCH_MEDIA = window.matchMedia
let ids: { near: string; far: string }
let doc: Y.Doc

beforeEach(() => {
  phone = false
  localStorage.clear()
  // `useIsMobile` reads `(max-width: 767px)`; reduced motion makes every pan and zoom immediate.
  window.matchMedia = ((q: string) => ({ matches: q.includes('max-width') ? phone : q.includes('reduced-motion'), addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as never
  rpc.api = new Proxy({}, { get: (_, name: string) => async () => (name === 'load_session' ? new Promise(() => {}) : name.startsWith('list_') ? [] : null) })
  useConnection.setState({
    client: { call: async (m: string) => (m === 'whiteboard_sessions' ? [] : null) } as never,
    discovery: { ...useConnection.getState().discovery, phase: 'legacy' },
    info: { favorite_models: [], default_model: 'm/one' } as never,
  })
})

afterEach(() => {
  act(() => root.unmount())
  el.remove()
  document.body.innerHTML = ''
  window.matchMedia = MATCH_MEDIA
})

async function mount() {
  el = document.createElement('div')
  document.body.append(el)
  doc = new Y.Doc()
  ids = {
    near: addCard(doc, { kind: 'sticky', title: 'Near', x: 0, y: 0, w: 220, h: 150, source: { t: 'sticky', text: 'a' } }),
    far: addCard(doc, { kind: 'sticky', title: 'Far away', x: 3000, y: 2000, w: 220, h: 150, source: { t: 'sticky', text: 'b' } }),
  }
  const provider = { doc, meta: { title: 'Plan', kind: 'board' }, onStatus: () => () => {} }
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  root = createRoot(el)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(WhiteboardShell, { doc: 'wb-doc-1', provider: provider as never, frame: 'relative size-full' })))))
  await vi.waitFor(() => expect(el.querySelector('.react-flow__pane')).not.toBeNull())
}

const q = <T extends Element = HTMLElement>(sel: string) => document.querySelector<T>(sel)
const panel = () => q('aside[data-outline-panel]')
const row = (id: string) => q<HTMLButtonElement>(`aside [data-outline-id="${id}"]`)
/** The element that hides the canvas under the phone's full outline. */
const canvasLayer = () => q('.react-flow__pane')!.closest('[aria-hidden]')
const key = (k: string, init: KeyboardEventInit = {}, target: EventTarget = window) => act(async () => void target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init })))
const viewport = () => q('.react-flow__viewport')!.style.transform
const node = (id: string) => q(`.react-flow__node[data-id="${id}"] .wb-card`)!

describe('the outline on desktop and iPad: a side panel beside the live canvas', () => {
  it('opens with O at the left; the canvas stays visible and interactive beside it, and O closes it', async () => {
    await mount()
    expect(panel()).toBeNull()
    await key('o')
    expect(panel()).not.toBeNull()
    expect(panel()!.style.width).toBe('300px')
    expect(row(ids.near)).not.toBeNull()
    expect(canvasLayer()?.getAttribute('aria-hidden')).toBe('false')
    expect(canvasLayer()!.className).not.toMatch(/invisible|opacity-0|pointer-events-none/)
    // The canvas sits beside the panel, never under it.
    expect(q<HTMLElement>('[data-canvas-region]')!.style.left).toBe('300px')
    await key('o')
    expect(panel()).toBeNull()
    expect(q<HTMLElement>('[data-canvas-region]')!.style.left).toBe('0px')
  })

  it('a row selects its card on the canvas and brings it into view', async () => {
    await mount()
    await key('o')
    const before = viewport()
    await act(async () => row(ids.far)!.click())
    await vi.waitFor(() => expect(node(ids.far).classList.contains('selected')).toBe(true))
    expect(node(ids.near).classList.contains('selected')).toBe(false)
    expect(viewport()).not.toBe(before)
    expect(row(ids.far)!.getAttribute('aria-current')).toBe('true')
  })

  it('the pointer on a row highlights its card on the canvas; leaving clears it', async () => {
    await mount()
    await key('o')
    const li = row(ids.near)!.closest('li')!
    await act(async () => void li.dispatchEvent(new MouseEvent('pointerover', { bubbles: true, relatedTarget: null })))
    expect(node(ids.near).classList.contains('hover')).toBe(true)
    await act(async () => void li.dispatchEvent(new MouseEvent('pointerout', { bubbles: true, relatedTarget: document.body })))
    expect(node(ids.near).classList.contains('hover')).toBe(false)
  })

  it('a card selected on the canvas is marked in the panel', async () => {
    await mount()
    await key('o')
    expect(row(ids.near)!.getAttribute('aria-current')).toBeNull()
    await act(async () => q(`.react-flow__node[data-id="${ids.near}"]`)!.click())
    await vi.waitFor(() => expect(row(ids.near)!.getAttribute('aria-current')).toBe('true'))
    expect(row(ids.far)!.getAttribute('aria-current')).toBeNull()
  })

  it('Esc with the focus in the panel closes it; Present hides it', async () => {
    await mount()
    await key('o')
    row(ids.near)!.focus()
    await key('Escape', {}, row(ids.near)!)
    expect(panel()).toBeNull()
    await key('o')
    expect(panel()).not.toBeNull()
    await key('P', { shiftKey: true })
    expect(panel()).toBeNull()
  })

  it('no key typed in the panel reaches the canvas: Delete there archives nothing; ↑/↓ move between rows', async () => {
    await mount()
    await key('o')
    await act(async () => row(ids.near)!.click())
    row(ids.near)!.focus()
    for (const k of ['Delete', 'Backspace', 'Enter', 'h']) await key(k, {}, row(ids.near)!)
    expect(readBoard(doc).cards[ids.near]!.state).toBe('live')
    expect(panel()).not.toBeNull()
    await key('ArrowDown', {}, row(ids.near)!)
    expect(document.activeElement).toBe(row(ids.far))
    await key('ArrowUp', {}, row(ids.far)!)
    expect(document.activeElement).toBe(row(ids.near))
    // The same key outside the panel is the canvas's: the selected card goes.
    await key('Delete')
    expect(readBoard(doc).cards[ids.near]!.state).toBe('archived')
  })

  it('opening and closing the panel keeps what was on screen in place: the view moves back by the panel width', async () => {
    await mount()
    const at = () => {
      const m = /translate\((-?[\d.]+)px(?:, ?(-?[\d.]+)px)?\) scale\(([\d.]+)\)/.exec(viewport())!
      return { x: Number(m[1]), y: Number(m[2] ?? 0), zoom: Number(m[3]) }
    }
    const before = at()
    await key('o')
    expect(at()).toEqual({ ...before, x: before.x - 300 })
    await key('o')
    expect(at()).toEqual(before)
  })

  it('resizes via the right-edge handle, clamps to min/max, persists in localStorage, and resets on double-click', async () => {
    await mount()
    const frame = q<HTMLElement>('[data-whiteboard]')!
    vi.spyOn(frame, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1000, 800))

    await key('o')
    const handle = q<HTMLElement>('[data-outline-resizer]')!
    expect(handle).not.toBeNull()
    expect(panel()!.style.width).toBe('300px')

    // Drag wider by +150px → 450px
    await act(async () => {
      handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 300 }))
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 450 }))
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 450 }))
    })
    expect(panel()!.style.width).toBe('450px')
    expect(q<HTMLElement>('[data-canvas-region]')!.style.left).toBe('450px')
    expect(localStorage.getItem(OUTLINE_WIDTH_STORAGE_KEY)).toBe('450')

    // Drag past 60% of 1000px container → clamped to 600px
    await act(async () => {
      handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 450 }))
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 900 }))
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 900 }))
    })
    expect(panel()!.style.width).toBe('600px')
    expect(localStorage.getItem(OUTLINE_WIDTH_STORAGE_KEY)).toBe('600')

    // Drag below min 180px → clamped to 180px
    await act(async () => {
      handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 600 }))
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 50 }))
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 50 }))
    })
    expect(panel()!.style.width).toBe('180px')
    expect(localStorage.getItem(OUTLINE_WIDTH_STORAGE_KEY)).toBe('180')

    // Reload (remount) restores persisted 180px width
    act(() => root.unmount())
    el.remove()
    await mount()
    await key('o')
    expect(panel()!.style.width).toBe('180px')
    expect(q<HTMLElement>('[data-canvas-region]')!.style.left).toBe('180px')

    // Double-click handle resets to default 300px and persists
    const handleAfterReload = q<HTMLElement>('[data-outline-resizer]')!
    await act(async () => {
      handleAfterReload.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }))
    })
    expect(panel()!.style.width).toBe('300px')
    expect(q<HTMLElement>('[data-canvas-region]')!.style.left).toBe('300px')
    expect(localStorage.getItem(OUTLINE_WIDTH_STORAGE_KEY)).toBe('300')
  })

  it('clicking an outline item centers the target in the available graph space at the live outline width', async () => {
    await mount()
    const frame = q<HTMLElement>('[data-whiteboard]')!
    const region = q<HTMLElement>('[data-canvas-region]')!
    const canvasWrap = q<HTMLElement>('.wb-canvas')!
    vi.spyOn(frame, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1200, 800))
    // Simulate live layout: canvas starts at region's inline `left` and fills the remaining width.
    vi.spyOn(canvasWrap, 'getBoundingClientRect').mockImplementation(() => {
      const left = Number.parseFloat(region.style.left) || 0
      return new DOMRect(left, 0, 1200 - left, 800)
    })

    const at = () => {
      const m = /translate\((-?[\d.]+)px(?:, ?(-?[\d.]+)px)?\) scale\(([\d.]+)\)/.exec(viewport())!
      return { x: Number(m[1]), y: Number(m[2] ?? 0), zoom: Number(m[3]) }
    }
    // `far` card is at x=3000, y=2000, w=220, h=150 → world center (3110, 2075).
    const farCenterScreenX = () => {
      const left = Number.parseFloat(region.style.left) || 0
      const v = at()
      return left + (3110 * v.zoom + v.x)
    }

    // Open at default 300px → available graph space is [300, 1200], center = 750
    await key('o')
    await act(async () => row(ids.far)!.click())
    expect(farCenterScreenX()).toBeCloseTo(750, 2)

    // Resize outline to 480px → available graph space is [480, 1200], center = 840
    const handle = q<HTMLElement>('[data-outline-resizer]')!
    await act(async () => {
      handle.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 300 }))
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 480 }))
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 480 }))
    })
    expect(panel()!.style.width).toBe('480px')
    await act(async () => row(ids.far)!.click())
    expect(farCenterScreenX()).toBeCloseTo(840, 2)
  })
})

describe('the outline on a phone', () => {
  it('is the full default view, the canvas hidden under it, and no side panel', async () => {
    phone = true
    await mount()
    expect(panel()).toBeNull()
    expect(q('[aria-label="Whiteboard outline: Plan"], [aria-label^="Whiteboard outline"]')).not.toBeNull()
    expect(canvasLayer()?.getAttribute('aria-hidden')).toBe('true')
    expect(canvasLayer()!.className).toMatch(/invisible/)
  })
})

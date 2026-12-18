import '../settings/test-dom'
import { act, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { CompileOutput } from '@/lib/typst-types'
import { Present } from './Present'
import { PresentButton } from './PresentButton'

const svg = (bg: string, label: string) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 842 474"><path fill="${bg}" d="M0 0h842v474H0z"/><text>${label}</text></svg>`

function deck(pages = 3, slides = true): CompileOutput {
  return {
    key: 'k',
    ok: true,
    pages: Array.from({ length: pages }, (_, i) => ({ index: i, hash: `h${i}`, widthPt: 841.89, heightPt: 473.56, svg: svg(i === 1 ? '#16181d' : '#ffffff', `slide ${i}`) })),
    diagnostics: [],
    notes: [
      { page: 0, text: 'Welcome everyone.' },
      { page: 2, text: 'Numbers are illustrative.' },
      { page: 2, text: 'Second note.' },
    ],
    slides,
    cached: false,
    millis: 3,
  }
}

let root: Root | null = null
let host: HTMLDivElement | null = null

function mount(node: ReactNode) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => root!.render(node))
}

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = null
  host = null
})

const key = (k: string, init: KeyboardEventInit = {}) =>
  act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init }))
  })
const counter = () => document.querySelector('[data-present-counter]')?.textContent
const notes = () => document.querySelector('[data-present-notes]')
const currentAlt = () => document.querySelector('[data-present-stage] img[alt]:not([alt=""])')?.getAttribute('alt')

function swipe(fromX: number, toX: number, pointerType = 'touch') {
  const stage = document.querySelector('[data-present-stage]')!
  Object.defineProperty(stage, 'clientWidth', { configurable: true, value: 400 })
  // jsdom has no PointerEvent: a MouseEvent carrying the pointer fields React reads.
  const ev = (type: string, x: number) => {
    const e = new MouseEvent(type, { bubbles: true, clientX: x, clientY: 200 })
    Object.defineProperties(e, { pointerId: { value: 7 }, pointerType: { value: pointerType }, isPrimary: { value: true } })
    return e
  }
  act(() => {
    stage.dispatchEvent(ev('pointerdown', fromX))
    stage.dispatchEvent(ev('pointerup', toX))
  })
}

describe('Present', () => {
  it('steps through slides with keys and stays inside the deck', () => {
    mount(<Present output={deck()} title="deck.typ" onExit={() => {}} />)
    expect(counter()).toBe('1 / 3')
    expect(currentAlt()).toBe('Slide 1 of 3')
    key('ArrowLeft')
    expect(counter()).toBe('1 / 3')
    key('ArrowRight')
    key(' ')
    expect(counter()).toBe('3 / 3')
    key('PageDown')
    expect(counter()).toBe('3 / 3')
    key('Home')
    expect(counter()).toBe('1 / 3')
    key('End')
    key('PageUp')
    expect(counter()).toBe('2 / 3')
    expect(currentAlt()).toBe('Slide 2 of 3')
  })

  it('letterboxes with the current page background', () => {
    mount(<Present output={deck()} title="deck.typ" start={1} onExit={() => {}} />)
    const dialog = document.querySelector<HTMLElement>('[data-present]')!
    expect(dialog.style.background).toMatch(/#16181d|rgb\(22, 24, 29\)/)
    key('ArrowRight')
    expect(dialog.style.background).toMatch(/#ffffff|rgb\(255, 255, 255\)/)
  })

  it('keeps the neighbours of the current slide mounted for instant turns', () => {
    mount(<Present output={deck(5)} title="deck.typ" start={2} onExit={() => {}} />)
    const imgs = [...document.querySelectorAll('[data-present-stage] img')]
    expect(imgs).toHaveLength(3)
    expect(imgs.map((i) => decodeURIComponent(i.getAttribute('src')!).match(/slide (\d)/)?.[1])).toEqual(['1', '2', '3'])
  })

  it('toggles the notes panel with N and shows the current slide’s notes', () => {
    mount(<Present output={deck()} title="deck.typ" onExit={() => {}} />)
    expect(notes()).toBeNull()
    key('n')
    expect(notes()?.textContent).toContain('Welcome everyone.')
    key('ArrowRight')
    expect(notes()?.textContent).toContain('No notes for this slide.')
    key('ArrowRight')
    expect(notes()?.textContent).toContain('Numbers are illustrative.')
    expect(notes()?.textContent).toContain('Second note.')
    key('N')
    expect(notes()).toBeNull()
  })

  it('turns slides on a touch swipe, not on a mouse drag or a short touch', () => {
    mount(<Present output={deck()} title="deck.typ" onExit={() => {}} />)
    swipe(300, 100)
    expect(counter()).toBe('2 / 3')
    swipe(100, 300)
    expect(counter()).toBe('1 / 3')
    swipe(300, 100, 'mouse')
    expect(counter()).toBe('1 / 3')
    swipe(300, 280)
    expect(counter()).toBe('1 / 3')
  })

  it('exits on Esc and leaves chorded keys alone', () => {
    const onExit = vi.fn()
    mount(<Present output={deck()} title="deck.typ" onExit={onExit} />)
    key('ArrowRight', { metaKey: true })
    expect(counter()).toBe('1 / 3')
    key('Escape')
    expect(onExit).toHaveBeenCalledTimes(1)
  })

  it('clamps when a recompile leaves fewer pages than the current slide', () => {
    mount(<Present output={deck(3)} title="deck.typ" start={2} onExit={() => {}} />)
    act(() => root!.render(<Present output={deck(2)} title="deck.typ" start={2} onExit={() => {}} />))
    expect(counter()).toBe('2 / 2')
  })
})

describe('PresentButton', () => {
  it('renders only for slide decks', () => {
    mount(<PresentButton output={deck(3, false)} artifact="notes.typ" />)
    expect(host!.querySelector('button')).toBeNull()
  })

  it('opens present mode and closes it again on Esc', () => {
    mount(<PresentButton output={deck()} artifact="deck.typ" />)
    act(() => host!.querySelector('button')!.click())
    expect(document.querySelector('[data-present]')?.getAttribute('aria-label')).toBe('Presenting deck.typ')
    key('Escape')
    expect(document.querySelector('[data-present]')).toBeNull()
  })
})

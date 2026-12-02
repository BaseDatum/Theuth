import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test, vi } from 'vitest'
import * as Y from 'yjs'
import type { EngineProvider, SaveState } from '@/lib/doc/provider'
import type { SnapshotInfo } from '@/rpc/bindings/method.document.output'
import {
  NoteOutline,
  OUTLINE_MIN_HEADINGS,
  OUTLINE_STORAGE_KEY,
  type OutlineHeading,
  extractHeadings,
  headingDepth,
  headingsEqual,
  pickActiveHeading,
  readOutlinePref,
  writeOutlinePref,
} from './NoteOutline'
import { SaveStatus, formatSnapshotLabel, groupSnapshotsByDay } from './NotePage'

function makeBlock(type: string, id: string, text: string, attrs?: Record<string, unknown>, nested?: Y.XmlElement[]): Y.XmlElement {
  const container = new Y.XmlElement('blockContainer')
  container.setAttribute('id', id)
  const content = new Y.XmlElement(type)
  if (attrs) for (const [k, v] of Object.entries(attrs)) content.setAttribute(k, v as never)
  if (text) {
    const t = new Y.XmlText()
    t.insert(0, text)
    content.insert(0, [t])
  }
  container.insert(0, [content])
  if (nested && nested.length > 0) {
    const group = new Y.XmlElement('blockGroup')
    group.insert(0, nested)
    container.insert(1, [group])
  }
  return container
}

describe('NoteOutline pure helpers', () => {
  test('extractHeadings walks top-level and nested blocks, strips inline markup, and skips blank headings', () => {
    const doc = new Y.Doc()
    const frag = doc.getXmlFragment('document-store')
    const group = new Y.XmlElement('blockGroup')

    const formattedH2 = new Y.XmlElement('blockContainer')
    formattedH2.setAttribute('id', 'h2')
    const h2Inner = new Y.XmlElement('heading')
    h2Inner.setAttribute('level', 2 as never)
    const h2Text = new Y.XmlText()
    h2Text.insert(0, 'Design ', { bold: {} })
    h2Text.insert(7, 'Goals', { link: { href: 'https://example.com' } })
    h2Inner.insert(0, [h2Text])
    formattedH2.insert(0, [h2Inner])

    const nestedH4 = makeBlock('heading', 'h4', 'Deep Detail', { level: 4 })
    const toggle = makeBlock('toggleListItem', 't1', 'More details', undefined, [nestedH4])

    group.insert(0, [
      makeBlock('heading', 'h1', 'Overview', { level: 1 }),
      makeBlock('paragraph', 'p1', 'Body text'),
      makeBlock('heading', 'h-empty', '   ', { level: 2 }),
      formattedH2,
      makeBlock('heading', 'h3', 'Architecture', { level: 3 }),
      toggle,
      makeBlock('heading', 'h6', 'Footnote', { level: 6 }),
    ])
    frag.insert(0, [group])

    expect(extractHeadings(frag)).toEqual([
      { id: 'h1', level: 1, text: 'Overview' },
      { id: 'h2', level: 2, text: 'Design Goals' },
      { id: 'h3', level: 3, text: 'Architecture' },
      { id: 'h4', level: 4, text: 'Deep Detail' },
      { id: 'h6', level: 6, text: 'Footnote' },
    ])
  })

  test('headingsEqual detects identical vs modified heading lists', () => {
    const a: OutlineHeading[] = [
      { id: '1', level: 1, text: 'One' },
      { id: '2', level: 2, text: 'Two' },
    ]
    const b: OutlineHeading[] = [
      { id: '1', level: 1, text: 'One' },
      { id: '2', level: 2, text: 'Two' },
    ]
    expect(headingsEqual(a, b)).toBe(true)
    expect(headingsEqual(a, [a[0]!])).toBe(false)
    expect(headingsEqual(a, [a[0]!, { id: '2', level: 3, text: 'Two' }])).toBe(false)
    expect(headingsEqual(a, [a[0]!, { id: '2', level: 2, text: 'Changed' }])).toBe(false)
  })

  test('headingDepth normalizes H1–H3 and keeps H4–H6 indented', () => {
    expect(headingDepth(1, 1)).toBe(0)
    expect(headingDepth(2, 1)).toBe(1)
    expect(headingDepth(3, 1)).toBe(2)
    expect(headingDepth(4, 1)).toBe(3)
    expect(headingDepth(6, 1)).toBe(5)

    // Note starting at H2 shifts H2 to depth 0 while preserving H3/H4 indentation.
    expect(headingDepth(2, 2)).toBe(0)
    expect(headingDepth(3, 2)).toBe(1)
    expect(headingDepth(4, 2)).toBe(2)

    // Note with only H4–H6 stays indented (base capped at 3).
    expect(headingDepth(4, 4)).toBe(1)
    expect(headingDepth(5, 4)).toBe(2)
    expect(headingDepth(6, 4)).toBe(3)
  })

  test('pickActiveHeading prefers first visible heading, else last passed heading above threshold', () => {
    const hs: OutlineHeading[] = [
      { id: 'a', level: 1, text: 'A' },
      { id: 'b', level: 2, text: 'B' },
      { id: 'c', level: 2, text: 'C' },
    ]
    const tops = new Map([
      ['a', -400],
      ['b', -120],
      ['c', 500],
    ])
    // When 'b' and 'c' are both intersecting, first in document order wins.
    expect(pickActiveHeading(hs, new Set(['c', 'b']), tops)).toBe('b')
    // When nothing intersects the band, the last heading scrolled past (top <= threshold) stays active.
    expect(pickActiveHeading(hs, new Set(), tops)).toBe('b')
    // When everything is below the viewport top, fall back to the first heading.
    expect(pickActiveHeading(hs, new Set(), new Map([['a', 200], ['b', 500], ['c', 800]]))).toBe('a')
    expect(pickActiveHeading([], new Set(), new Map())).toBeNull()
  })

  test('readOutlinePref and writeOutlinePref persist preference safely', () => {
    const store = new Map<string, string>()
    const mem: Pick<Storage, 'getItem' | 'setItem'> = {
      getItem: (k) => store.get(k) ?? null,
      setItem: (k, v) => {
        store.set(k, v)
      },
    }
    expect(readOutlinePref(mem)).toBe(true)
    writeOutlinePref(false, mem)
    expect(store.get(OUTLINE_STORAGE_KEY)).toBe('false')
    expect(readOutlinePref(mem)).toBe(false)
    writeOutlinePref(true, mem)
    expect(readOutlinePref(mem)).toBe(true)
    expect(readOutlinePref(null)).toBe(true)
  })
})

describe('NoteOutline render', () => {
  test('renders nothing when fewer than 2 headings exist', () => {
    expect(OUTLINE_MIN_HEADINGS).toBe(2)
    expect(renderToStaticMarkup(createElement(NoteOutline, { headings: [] }))).toBe('')
    expect(
      renderToStaticMarkup(createElement(NoteOutline, { headings: [{ id: 'h1', level: 1, text: 'Only one' }] })),
    ).toBe('')
  })

  test('renders .note-outline with headings, indentation, active marker, and stats footer', () => {
    const headings: OutlineHeading[] = [
      { id: 'h1', level: 1, text: 'Intro' },
      { id: 'h2', level: 2, text: 'Details' },
      { id: 'h4', level: 4, text: 'Sub-detail' },
    ]
    const html = renderToStaticMarkup(
      createElement(NoteOutline, {
        docId: 'doc-1',
        headings,
        stats: { words: 460, characters: 2800, charactersNoSpaces: 2340, readingMinutes: 2 },
        onClose: () => {},
      }),
    )
    expect(html).toContain('class="note-outline ')
    expect(html).toContain('aria-label="Document outline"')
    expect(html).toContain('Intro')
    expect(html).toContain('Details')
    expect(html).toContain('Sub-detail')
    expect(html).toContain('data-level="4"')
    expect(html).toContain('aria-current="location"')
    expect(html).toContain('aria-label="Hide outline"')
    expect(html).toContain('460 words')
    expect(html).toContain('2 min read')
    expect(html).toContain('2,800 chars')
  })

  test('clicking a heading scrolls smoothly to the block, pulses it, and supports keyboard navigation', () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const docCol = document.createElement('div')
    docCol.setAttribute('data-doc', 'doc-scroll')
    const h1El = document.createElement('div')
    h1El.className = 'bn-block'
    h1El.setAttribute('data-id', 'h1')
    const h2El = document.createElement('div')
    h2El.className = 'bn-block'
    h2El.setAttribute('data-id', 'h2')
    const scrollIntoView = vi.fn()
    h2El.scrollIntoView = scrollIntoView
    docCol.append(h1El, h2El)
    document.body.appendChild(docCol)

    const headings: OutlineHeading[] = [
      { id: 'h1', level: 1, text: 'First' },
      { id: 'h2', level: 2, text: 'Second' },
    ]
    const root = createRoot(host)
    try {
      act(() => {
        root.render(createElement(NoteOutline, { docId: 'doc-scroll', headings }))
      })
      const buttons = host.querySelectorAll<HTMLButtonElement>('button[data-outline-item]')
      expect(buttons).toHaveLength(2)

      // Click second heading -> smooth scroll + pulse highlight + aria-current
      act(() => {
        buttons[1]!.click()
      })
      expect(scrollIntoView).toHaveBeenCalledWith({ behavior: 'smooth', block: 'start' })
      expect(h2El.classList.contains('theuth-cite-pulse')).toBe(true)
      expect(buttons[1]!.getAttribute('aria-current')).toBe('location')

      // ArrowDown wraps from second back to first; ArrowUp moves back to second.
      buttons[1]!.focus()
      const list = host.querySelector('ol')!
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
      })
      expect(document.activeElement).toBe(buttons[0])
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }))
      })
      expect(document.activeElement).toBe(buttons[1])
    } finally {
      act(() => {
        root.unmount()
      })
      host.remove()
      docCol.remove()
    }
  })
})

describe('NotePage chrome helpers', () => {
  const stubProvider = (saveState: SaveState, updatedMs?: number): EngineProvider =>
    ({
      saveState,
      onSaveState: () => () => {},
      retry: () => {},
      meta: updatedMs ? { updated_ms: updatedMs } : null,
    }) as unknown as EngineProvider

  test('SaveStatus renders Saving…, Offline, Error with Retry, and Edited relative time', () => {
    const saving = renderToStaticMarkup(
      createElement(SaveStatus, {
        provider: stubProvider({ pending: 1, lastSavedAt: null, error: null }),
        status: { kind: 'live' },
      }),
    )
    expect(saving).toContain('Saving…')

    const offline = renderToStaticMarkup(
      createElement(SaveStatus, {
        provider: stubProvider({ pending: 0, lastSavedAt: null, error: null }),
        status: { kind: 'offline', queued: 2 },
      }),
    )
    expect(offline).toContain('Offline — changes kept locally')

    const errored = renderToStaticMarkup(
      createElement(SaveStatus, {
        provider: stubProvider({ pending: 0, lastSavedAt: null, error: 'network down' }),
        status: { kind: 'offline', queued: 1 },
      }),
    )
    expect(errored).toContain('Save failed')
    expect(errored).toContain('Retry')

    const edited = renderToStaticMarkup(
      createElement(SaveStatus, {
        provider: stubProvider({ pending: 0, lastSavedAt: Date.now() - 180_000, error: null }),
        status: { kind: 'live' },
      }),
    )
    expect(edited).toContain('Edited 3m ago')
  })

  test('formatSnapshotLabel turns engine slugs into human-readable labels', () => {
    expect(formatSnapshotLabel('auto')).toBe('Automatic snapshot')
    expect(formatSnapshotLabel('before-import')).toBe('Before import')
    expect(formatSnapshotLabel('before-agent')).toBe('Before agent edit')
    expect(formatSnapshotLabel('my_custom-checkpoint')).toBe('My custom checkpoint')
    expect(formatSnapshotLabel('')).toBe('Snapshot')
  })

  test('groupSnapshotsByDay groups newest-first by local calendar day', () => {
    const now = new Date(2026, 11, 2, 15, 0, 0).getTime() // Dec 2, 2026 15:00 local
    const snap = (name: string, atMs: number, label = 'auto'): SnapshotInfo => ({
      name,
      label,
      at_ms: atMs,
      bytes: 1024,
    })
    const list: SnapshotInfo[] = [
      snap('s-old', new Date(2026, 8, 15, 9, 30).getTime()),
      snap('s-today-1', new Date(2026, 11, 2, 10, 0).getTime()),
      snap('s-today-2', new Date(2026, 11, 2, 14, 0).getTime()),
      snap('s-yest', new Date(2026, 11, 1, 18, 0).getTime()),
    ]
    const groups = groupSnapshotsByDay(list, now)
    expect(groups.map((g) => g.label)).toEqual(['Today', 'Yesterday', 'Sep 15'])
    expect(groups[0]?.items.map((s) => s.name)).toEqual(['s-today-2', 's-today-1'])
  })
})

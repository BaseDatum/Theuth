import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import * as Y from 'yjs'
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
})

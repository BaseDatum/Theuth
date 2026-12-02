import { describe, expect, test } from 'vitest'
import * as Y from 'yjs'
import {
  WORDS_PER_MINUTE,
  computeNoteStats,
  countWords,
  estimateReadingMinutes,
  extractFragmentText,
  formatCharCount,
  formatRelativeEdited,
  formatReadingTime,
  formatStatsCompact,
  formatStatsFull,
  formatWordCount,
  statsFromFragment,
  xmlTextPlain,
} from './NoteStats'

function makeBlock(type: string, id: string, text: string, attrs?: Record<string, unknown>): Y.XmlElement {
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
  return container
}

describe('NoteStats pure helpers', () => {
  test('countWords handles empty, whitespace, punctuation, contractions, numbers, and CJK', () => {
    expect(countWords('')).toBe(0)
    expect(countWords('   \n\t  ')).toBe(0)
    expect(countWords('— ... !!!')).toBe(0)
    expect(countWords('Hello, world!')).toBe(2)
    expect(countWords("Don't stop — real-time 2026 notes.")).toBe(5)
    expect(countWords('你好世界')).toBe(4)
    expect(countWords('Hello 世界 42')).toBe(4)
  })

  test('estimateReadingMinutes uses 230 wpm and rounds up for non-empty text', () => {
    expect(WORDS_PER_MINUTE).toBe(230)
    expect(estimateReadingMinutes(0)).toBe(0)
    expect(estimateReadingMinutes(1)).toBe(1)
    expect(estimateReadingMinutes(230)).toBe(1)
    expect(estimateReadingMinutes(231)).toBe(2)
    expect(estimateReadingMinutes(690)).toBe(3)
  })

  test('computeNoteStats computes words, characters, charactersNoSpaces, and readingMinutes', () => {
    expect(computeNoteStats('')).toEqual({ words: 0, characters: 0, charactersNoSpaces: 0, readingMinutes: 0 })
    expect(computeNoteStats('Hello world\nNext line')).toEqual({
      words: 4,
      characters: 21,
      charactersNoSpaces: 18,
      readingMinutes: 1,
    })
  })

  test('xmlTextPlain strips inline formatting and link attributes from Y.XmlText', () => {
    const doc = new Y.Doc()
    const frag = doc.getXmlFragment('document-store')
    const el = new Y.XmlElement('paragraph')
    const txt = new Y.XmlText()
    txt.insert(0, 'Bold ', { bold: {} })
    txt.insert(5, 'link', { link: { href: 'https://example.com' } })
    el.insert(0, [txt])
    frag.insert(0, [el])

    // `toString()` includes XML attribute wrappers, while `xmlTextPlain()` strips them cleanly.
    expect(txt.toString()).toContain('<bold>')
    expect(xmlTextPlain(txt)).toBe('Bold link')
  })

  test('extractFragmentText and statsFromFragment walk BlockNote tree, separate blocks, and skip frontmatter', () => {
    const doc = new Y.Doc()
    const frag = doc.getXmlFragment('document-store')
    const group = new Y.XmlElement('blockGroup')

    const fmContainer = new Y.XmlElement('blockContainer')
    fmContainer.setAttribute('id', 'fm')
    const fm = new Y.XmlElement('frontmatter')
    fm.setAttribute('yaml', 'title: Secret Metadata\ntags: [a, b]')
    const fmText = new Y.XmlText()
    fmText.insert(0, 'ignored frontmatter text')
    fm.insert(0, [fmText])
    fmContainer.insert(0, [fm])

    const h1 = makeBlock('heading', 'h1', 'Project Plan', { level: 1 })
    const p1 = makeBlock('paragraph', 'p1', 'Ship the outline rail.')
    const nestedGroup = new Y.XmlElement('blockGroup')
    nestedGroup.insert(0, [makeBlock('bulletListItem', 'li1', 'Nested item')])
    p1.insert(1, [nestedGroup])

    group.insert(0, [fmContainer, h1, p1])
    frag.insert(0, [group])

    expect(extractFragmentText(frag)).toBe('Project Plan\nShip the outline rail.\nNested item')
    expect(statsFromFragment(frag)).toEqual({
      words: 8,
      characters: 47,
      charactersNoSpaces: 40,
      readingMinutes: 1,
    })
  })

  test('formatting helpers handle singular, plural, thousands separators, and empty state', () => {
    expect(formatWordCount(0)).toBe('0 words')
    expect(formatWordCount(1)).toBe('1 word')
    expect(formatWordCount(1234)).toBe('1,234 words')
    expect(formatCharCount(1)).toBe('1 char')
    expect(formatCharCount(2510)).toBe('2,510 chars')
    expect(formatReadingTime(0)).toBe('0 min read')
    expect(formatReadingTime(4)).toBe('4 min read')

    expect(formatStatsCompact({ words: 0, characters: 0, charactersNoSpaces: 0, readingMinutes: 0 })).toBe('0 words')
    expect(formatStatsCompact({ words: 420, characters: 2510, charactersNoSpaces: 2090, readingMinutes: 2 })).toBe('420 words · 2 min read')
    expect(formatStatsFull({ words: 0, characters: 0, charactersNoSpaces: 0, readingMinutes: 0 })).toBe('0 words · 0 chars')
    expect(formatStatsFull({ words: 420, characters: 2510, charactersNoSpaces: 2090, readingMinutes: 2 })).toBe('420 words · 2,510 chars · 2 min read')
  })

  test('formatRelativeEdited formats recent and older timestamps cleanly', () => {
    const now = Date.UTC(2026, 11, 2, 12, 0, 0) // Dec 2, 2026
    expect(formatRelativeEdited(now - 5_000, now)).toBe('Edited just now')
    expect(formatRelativeEdited(now - 59_000, now)).toBe('Edited just now')
    expect(formatRelativeEdited(now - 2 * 60_000, now)).toBe('Edited 2m ago')
    expect(formatRelativeEdited(now - 3 * 3_600_000, now)).toBe('Edited 3h ago')
    expect(formatRelativeEdited(now - 2 * 86_400_000, now)).toBe('Edited 2d ago')
    expect(formatRelativeEdited(Date.UTC(2026, 8, 28, 10, 0, 0), now)).toMatch(/^Edited Sep 28$/)
    expect(formatRelativeEdited(Date.UTC(2025, 8, 28, 10, 0, 0), now)).toMatch(/^Edited Sep 28, 2025$/)
  })
})

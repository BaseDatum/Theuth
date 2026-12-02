import { links } from '@theuth/documents/schema'
import { Schema } from 'prosemirror-model'
import { EditorState, TextSelection } from 'prosemirror-state'
import { describe, expect, test, vi } from 'vitest'
import { parseTheuthHref } from '@/lib/citations'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import {
  buildNoteLinkContent,
  buildNoteLinkItems,
  createNoteItemLabel,
  filterNoteLinkCandidates,
  formatNoteRelativeDate,
  insertNoteLink,
  noteLinkHref,
  resolveCreatedNoteProject,
  shouldOpenNoteLinks,
} from './noteLinks'

function makeNote(overrides: Partial<DocSummary> & { id: string; title: string }): DocSummary {
  return {
    kind: 'note',
    binding: 'note',
    created_ms: 1_700_000_000_000,
    updated_ms: 1_700_000_000_000,
    bytes: 120,
    project: null,
    ...overrides,
  }
}

describe('noteLinkHref and buildNoteLinkContent', () => {
  test('produces canonical theuth://notes/<id> href accepted by schema and citation parser', () => {
    const href = noteLinkHref('note-abc123')
    expect(href).toBe('theuth://notes/note-abc123')
    expect(links.isValidLink(href)).toBe(true)
    expect(parseTheuthHref(href)).toEqual({
      href: 'theuth://notes/note-abc123',
      kind: 'notes',
      id: 'note-abc123',
      locator: null,
      sha8: null,
    })
  })

  test('buildNoteLinkContent creates inline link followed by an unlinked trailing space', () => {
    expect(buildNoteLinkContent('Architecture Plan', 'n1')).toEqual([
      { type: 'link', href: 'theuth://notes/n1', content: 'Architecture Plan' },
      { type: 'text', text: ' ', styles: {} },
    ])
    expect(buildNoteLinkContent('   ', 'n2')).toEqual([
      { type: 'link', href: 'theuth://notes/n2', content: 'Untitled' },
      { type: 'text', text: ' ', styles: {} },
    ])
  })

  test('insertNoteLink inserts link + space and restores editor focus', () => {
    const insertInlineContent = vi.fn()
    const focus = vi.fn()
    const fakeEditor = { insertInlineContent, focus } as unknown as Parameters<typeof insertNoteLink>[0]

    insertNoteLink(fakeEditor, 'Roadmap', 'id-42')
    expect(insertInlineContent).toHaveBeenCalledWith([
      { type: 'link', href: 'theuth://notes/id-42', content: 'Roadmap' },
      { type: 'text', text: ' ', styles: {} },
    ])
    expect(focus).toHaveBeenCalledTimes(1)
  })
})

describe('filterNoteLinkCandidates', () => {
  const notes: DocSummary[] = [
    makeNote({ id: 'current', title: 'Current Note', updated_ms: 9_000 }),
    makeNote({ id: 'old', title: 'Alpha Old', updated_ms: 1_000 }),
    makeNote({ id: 'new', title: 'Beta New', updated_ms: 5_000 }),
    makeNote({ id: 'mid', title: 'Project Alpha Notes', updated_ms: 3_000 }),
    makeNote({ id: 'exact', title: 'Alpha', updated_ms: 500 }),
    makeNote({ id: 'sub', title: 'Prealpha Draft', updated_ms: 8_000 }),
    makeNote({ id: 'proj', title: 'Sprint Board', kind: 'board', project: 'alpha-team', updated_ms: 7_000 }),
  ]

  test('excludes currentNoteId and sorts empty query by most recent first', () => {
    const result = filterNoteLinkCandidates(notes, '', 'current')
    expect(result.map((n) => n.id)).toEqual(['sub', 'proj', 'new', 'mid', 'old', 'exact'])
    expect(result.some((n) => n.id === 'current')).toBe(false)
  })

  test('ranks exact > prefix > word-prefix > substring > project match', () => {
    const result = filterNoteLinkCandidates(notes, '  alpha ', 'current')
    expect(result.map((n) => n.id)).toEqual([
      'exact', // rank 0: exact title
      'old',   // rank 1: starts with 'alpha'
      'mid',   // rank 2: word starts with 'alpha'
      'sub',   // rank 3: substring in title
      'proj',  // rank 4: substring in project
    ])
  })

  test('breaks ties within the same match rank by updated_ms descending', () => {
    const tied = [
      makeNote({ id: 'a', title: 'Design v1', updated_ms: 100 }),
      makeNote({ id: 'b', title: 'Design v2', updated_ms: 300 }),
      makeNote({ id: 'c', title: 'Design v3', updated_ms: 200 }),
    ]
    const result = filterNoteLinkCandidates(tied, 'design')
    expect(result.map((n) => n.id)).toEqual(['b', 'c', 'a'])
  })

  test('respects limit', () => {
    const result = filterNoteLinkCandidates(notes, '', 'current', 2)
    expect(result).toHaveLength(2)
    expect(result.map((n) => n.id)).toEqual(['sub', 'proj'])
  })
})

describe('buildNoteLinkItems', () => {
  const sample: DocSummary[] = [
    makeNote({ id: 'n1', title: 'Meeting Notes', updated_ms: 2_000 }),
    makeNote({ id: 'n2', title: 'Roadmap', kind: 'board', project: 'core', updated_ms: 4_000 }),
  ]

  test('omits create item on empty query when notes exist', () => {
    const items = buildNoteLinkItems(sample, '', null)
    expect(items.map((i) => i.id)).toEqual(['n2', 'n1'])
    expect(items.every((i) => i.kind === 'note')).toBe(true)
  })

  test('appends final create item whenever query is non-empty', () => {
    const items = buildNoteLinkItems(sample, 'Road', null)
    expect(items).toHaveLength(2)
    expect(items[0]).toMatchObject({ kind: 'note', id: 'n2', title: 'Roadmap', docKind: 'board', project: 'core' })
    expect(items[1]).toEqual({ kind: 'create', id: '__create__', title: 'Road' })
  })

  test('shows create item even when no notes match query or workspace has no other notes', () => {
    const unmatched = buildNoteLinkItems(sample, 'Brand New Spec', null)
    expect(unmatched).toEqual([{ kind: 'create', id: '__create__', title: 'Brand New Spec' }])

    const onlyCurrent = buildNoteLinkItems([sample[0]!], '', 'n1')
    expect(onlyCurrent).toEqual([{ kind: 'create', id: '__create__', title: '' }])
  })
})

describe('formatting helpers', () => {
  test('createNoteItemLabel uses typographic quotes for non-empty query', () => {
    expect(createNoteItemLabel('Q4 Plan')).toBe('Create note “Q4 Plan”')
    expect(createNoteItemLabel('  Q4 Plan  ')).toBe('Create note “Q4 Plan”')
    expect(createNoteItemLabel('')).toBe('Create new note')
  })

  test('formatNoteRelativeDate formats compact relative ages', () => {
    const now = Date.UTC(2026, 11, 2, 12, 0, 0)
    expect(formatNoteRelativeDate(now - 30_000, now)).toBe('30s')
    expect(formatNoteRelativeDate(BigInt(now - 5 * 60_000), now)).toBe('5m')
    expect(formatNoteRelativeDate(now - 2 * 3_600_000, now)).toBe('2h')
    expect(formatNoteRelativeDate(now - 3 * 86_400_000, now)).toBe('3d')
    expect(formatNoteRelativeDate(0, now)).toBe('')
  })
})

describe('shouldOpenNoteLinks', () => {
  const pmSchema = new Schema({
    nodes: {
      doc: { content: 'block+' },
      paragraph: { content: 'text*', group: 'block', toDOM: () => ['p', 0] },
      codeBlock: { content: 'text*', group: 'block', code: true, toDOM: () => ['pre', 0] },
      frontmatter: { content: 'text*', group: 'block', toDOM: () => ['div', 0] },
      text: { group: 'inline' },
    },
  })

  test('allows opening in normal text blocks and blocks opening in codeBlock / frontmatter', () => {
    const doc = pmSchema.nodes.doc.create(null, [
      pmSchema.nodes.paragraph.create(null, pmSchema.text('hello')),
      pmSchema.nodes.codeBlock.create(null, pmSchema.text('arr[[0]]')),
      pmSchema.nodes.frontmatter.create(null, pmSchema.text('tags: [[]]')),
    ])
    const state = EditorState.create({ doc })

    // Cursor inside paragraph (pos 2)
    const pTr = state.tr.setSelection(TextSelection.create(doc, 2))
    expect(shouldOpenNoteLinks(pTr)).toBe(true)

    // Cursor inside codeBlock (paragraph nodeSize = 7 -> codeBlock content starts at 8)
    const codePos = doc.child(0).nodeSize + 2
    const cTr = state.tr.setSelection(TextSelection.create(doc, codePos))
    expect(shouldOpenNoteLinks(cTr)).toBe(false)

    // Cursor inside frontmatter
    const fmPos = doc.child(0).nodeSize + doc.child(1).nodeSize + 2
    const fmTr = state.tr.setSelection(TextSelection.create(doc, fmPos))
    expect(shouldOpenNoteLinks(fmTr)).toBe(false)
  })
})

describe('resolveCreatedNoteProject', () => {
  const notes: DocSummary[] = [
    makeNote({ id: 'n1', title: 'Alpha', project: 'atlas' }),
    makeNote({ id: 'n2', title: 'Unfiled', project: null }),
  ]

  test('prefers an explicit project prop when provided', () => {
    expect(resolveCreatedNoteProject('override', notes, 'n1')).toBe('override')
    expect(resolveCreatedNoteProject('override', notes, null)).toBe('override')
  })

  test('infers the current note project when no explicit project prop is set', () => {
    expect(resolveCreatedNoteProject(null, notes, 'n1')).toBe('atlas')
    expect(resolveCreatedNoteProject(undefined, notes, 'n1')).toBe('atlas')
  })

  test('returns null when current note is unfiled, missing, or unknown', () => {
    expect(resolveCreatedNoteProject(null, notes, 'n2')).toBeNull()
    expect(resolveCreatedNoteProject(null, notes, 'missing')).toBeNull()
    expect(resolveCreatedNoteProject(null, notes, null)).toBeNull()
  })
})

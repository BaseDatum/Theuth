import { describe, expect, test } from 'vitest'
import {
  applyLibraryFilter,
  clearTypeTokens,
  countByType,
  extractCompletedTokenOnSpace,
  formatRelativeUpdated,
  formatToken,
  getOmniboxSuggestions,
  INITIAL_FILTER_STATE,
  LIBRARY_TYPES,
  type LibraryItem,
  normalizeLibraryType,
  parseQueryInput,
  parseSingleToken,
  parseUpdatedCutoff,
  readFilterValues,
  removeTokenAt,
  replaceTrailingFragment,
  setProjectToken,
  setUpdatedToken,
  stripTrailingFragment,
  toggleTypeToken,
  upsertToken,
} from './libraryFilter'

const NOW = new Date(2026, 11, 3, 15, 0, 0).getTime() // 2026-12-03 15:00 local
const HOUR = 3_600_000
const DAY = 86_400_000

const SAMPLE_ITEMS: LibraryItem[] = [
  { key: 'note:n1', id: 'n1', type: 'note', title: 'Unified Library Plan', project: 'theuth', updatedMs: NOW - 15 * 60_000 },
  { key: 'board:b1', id: 'b1', type: 'board', title: 'Release Checklist Board', project: 'q4-launch', updatedMs: NOW - 3 * DAY },
  { key: 'whiteboard:w1', id: 'w1', type: 'whiteboard', title: 'Navigation Wireframes', project: 'theuth', updatedMs: NOW - 2 * HOUR },
  { key: 'deck:d1', id: 'd1', type: 'deck', title: 'Workspace Pulse', project: null, updatedMs: NOW - 30 * 60_000 },
  { key: 'artifact:a1', id: 'a1', type: 'artifact', title: 'Latency Benchmark Report', project: 'infra', updatedMs: NOW - 5 * HOUR },
  { key: 'knowledge:k1', id: 'k1', type: 'knowledge', title: 'Library Architecture Decision', project: 'theuth', updatedMs: NOW - 6 * DAY },
  { key: 'skill:s1', id: 's1', type: 'skill', title: 'release-cut', project: null, updatedMs: 0 },
  { key: 'terminal:t1', id: 't1', type: 'terminal', title: 'mac-studio — zsh', project: null, updatedMs: NOW - 10 * 60_000 },
  { key: 'notebook:nb1', id: 'nb1', type: 'notebook', title: 'Onboarding Research', project: 'q4-launch', updatedMs: NOW - 12 * DAY },
  { key: 'ask:ask1', id: 'ask1', type: 'ask', title: 'Compare cold start latency', project: null, updatedMs: NOW - 40 * DAY },
  { key: 'meeting:m1', id: 'm1', type: 'meeting', title: 'Design Critique', project: 'theuth', updatedMs: NOW - 4 * HOUR },
  { key: 'brief:br1', id: 'br1', type: 'brief', title: 'Acme Security Review', project: null, updatedMs: NOW - 2 * DAY },
]

describe('secrets exclusion', () => {
  test('LIBRARY_TYPES never includes secret or secrets', () => {
    expect((LIBRARY_TYPES as readonly string[]).includes('secret')).toBe(false)
    expect((LIBRARY_TYPES as readonly string[]).includes('secrets')).toBe(false)
  })

  test('normalizeLibraryType and parseSingleToken reject secret and secrets', () => {
    expect(normalizeLibraryType('secret')).toBeNull()
    expect(normalizeLibraryType('secrets')).toBeNull()
    expect(parseSingleToken('type:secret')).toBeNull()
    expect(parseSingleToken('type:secrets')).toBeNull()
  })

  test('parseQueryInput leaves type:secret as plain text rather than a filter token', () => {
    const parsed = parseQueryInput('type:secret type:note hello')
    expect(parsed.tokens).toEqual([{ kind: 'type', value: 'note' }])
    expect(parsed.text).toBe('type:secret hello')
  })

  test('omnibox suggestions never offer secret or secrets', () => {
    const typeSugs = getOmniboxSuggestions({ input: 'type:', tokens: [] })
    expect(typeSugs.some((s) => s.label.toLowerCase().includes('secret'))).toBe(false)
    const secSugs = getOmniboxSuggestions({ input: 'type:sec', tokens: [] })
    expect(secSugs).toEqual([])
  })
})

describe('token parsing and normalization', () => {
  test('normalizes canonical types and common aliases', () => {
    expect(normalizeLibraryType('note')).toBe('note')
    expect(normalizeLibraryType('Notes')).toBe('note')
    expect(normalizeLibraryType('boards')).toBe('board')
    expect(normalizeLibraryType('wb')).toBe('whiteboard')
    expect(normalizeLibraryType('canvas')).toBe('whiteboard')
    expect(normalizeLibraryType('briefs')).toBe('brief')
    expect(normalizeLibraryType('asks')).toBe('ask')
    expect(normalizeLibraryType('term')).toBe('terminal')
    expect(normalizeLibraryType('unknown')).toBeNull()
  })

  test('parseSingleToken parses type, project (including quoted), and updated tokens', () => {
    expect(parseSingleToken('type:meeting')).toEqual({ kind: 'type', value: 'meeting' })
    expect(parseSingleToken('project:theuth')).toEqual({ kind: 'project', value: 'theuth' })
    expect(parseSingleToken('project:"my app"')).toEqual({ kind: 'project', value: 'my app' })
    expect(parseSingleToken('updated:7d')).toEqual({ kind: 'updated', value: '7d' })
    expect(parseSingleToken('updated:24h')).toEqual({ kind: 'updated', value: '24h' })
    expect(parseSingleToken('updated:today')).toEqual({ kind: 'updated', value: 'today' })
    expect(parseSingleToken('updated:0d')).toBeNull()
    expect(parseSingleToken('updated:bogus')).toBeNull()
    expect(parseSingleToken('foo:bar')).toBeNull()
  })

  test('extractCompletedTokenOnSpace extracts trailing token on space and preserves leading text', () => {
    expect(extractCompletedTokenOnSpace('type:note ')).toEqual({
      token: { kind: 'type', value: 'note' },
      remaining: '',
    })
    expect(extractCompletedTokenOnSpace('latency type:artifact ')).toEqual({
      token: { kind: 'type', value: 'artifact' },
      remaining: 'latency',
    })
    expect(extractCompletedTokenOnSpace('project:"my app" ')).toEqual({
      token: { kind: 'project', value: 'my app' },
      remaining: '',
    })
    expect(extractCompletedTokenOnSpace('type:note')).toBeNull()
    expect(extractCompletedTokenOnSpace('type:secret ')).toBeNull()
  })

  test('formatToken quotes values containing spaces', () => {
    expect(formatToken({ kind: 'project', value: 'theuth' })).toBe('project:theuth')
    expect(formatToken({ kind: 'project', value: 'my app' })).toBe('project:"my app"')
  })
})

describe('token state synchronization', () => {
  test('type tokens are multi-select and deduplicated; project and updated are single-valued', () => {
    let tokens = upsertToken([], { kind: 'type', value: 'note' })
    tokens = upsertToken(tokens, { kind: 'type', value: 'meeting' })
    tokens = upsertToken(tokens, { kind: 'type', value: 'note' }) // dedup
    tokens = upsertToken(tokens, { kind: 'project', value: 'theuth' })
    tokens = upsertToken(tokens, { kind: 'project', value: 'infra' }) // replaces
    tokens = upsertToken(tokens, { kind: 'updated', value: '7d' })
    tokens = upsertToken(tokens, { kind: 'updated', value: '24h' }) // replaces

    expect(tokens).toEqual([
      { kind: 'type', value: 'note' },
      { kind: 'type', value: 'meeting' },
      { kind: 'project', value: 'infra' },
      { kind: 'updated', value: '24h' },
    ])

    const values = readFilterValues(tokens)
    expect([...values.types]).toEqual(['note', 'meeting'])
    expect(values.project).toBe('infra')
    expect(values.updated).toBe('24h')
  })

  test('chip toggles, All clear, select sync, and removeTokenAt stay consistent', () => {
    let tokens = toggleTypeToken([], 'note')
    tokens = toggleTypeToken(tokens, 'deck')
    expect(readFilterValues(tokens).types).toEqual(new Set(['note', 'deck']))

    tokens = toggleTypeToken(tokens, 'note')
    expect(readFilterValues(tokens).types).toEqual(new Set(['deck']))

    tokens = setProjectToken(tokens, 'theuth')
    tokens = setUpdatedToken(tokens, '7d')
    tokens = clearTypeTokens(tokens)
    expect(tokens).toEqual([
      { kind: 'project', value: 'theuth' },
      { kind: 'updated', value: '7d' },
    ])

    tokens = setProjectToken(tokens, null)
    tokens = setUpdatedToken(tokens, null)
    expect(tokens).toEqual([])

    expect(removeTokenAt([{ kind: 'type', value: 'note' }, { kind: 'type', value: 'deck' }], 0)).toEqual([
      { kind: 'type', value: 'deck' },
    ])
  })
})

describe('filtering, counts, and sorting', () => {
  test('default state returns all items newest-updated first with accurate counts', () => {
    const res = applyLibraryFilter(SAMPLE_ITEMS, INITIAL_FILTER_STATE, NOW)
    expect(res.items).toHaveLength(SAMPLE_ITEMS.length)
    expect(res.items[0]!.key).toBe('terminal:t1')
    expect(res.items[1]!.key).toBe('note:n1')
    // Skill with updatedMs = 0 sorts last
    expect(res.items[res.items.length - 1]!.key).toBe('skill:s1')
    expect(res.counts.all).toBe(SAMPLE_ITEMS.length)
    expect(res.counts.byType.note).toBe(1)
    expect(res.counts.byType.brief).toBe(1)
  })

  test('free text matches title case-insensitively', () => {
    const res = applyLibraryFilter(SAMPLE_ITEMS, { ...INITIAL_FILTER_STATE, text: 'LATENCY' }, NOW)
    expect(res.items.map((i) => i.key)).toEqual(['artifact:a1', 'ask:ask1'])
    expect(res.counts.all).toBe(2)
    expect(res.counts.byType.artifact).toBe(1)
    expect(res.counts.byType.ask).toBe(1)
    expect(res.counts.byType.note).toBe(0)
  })

  test('multi-select type chips filter rows while preserving other type counts', () => {
    const res = applyLibraryFilter(
      SAMPLE_ITEMS,
      {
        tokens: [
          { kind: 'project', value: 'theuth' },
          { kind: 'type', value: 'note' },
        ],
        text: '',
        sort: 'updated',
      },
      NOW,
    )
    expect(res.items.map((i) => i.key)).toEqual(['note:n1'])
    // Counts reflect `project:theuth` across ALL types (note, whiteboard, knowledge, meeting)
    expect(res.counts.all).toBe(4)
    expect(res.counts.byType.note).toBe(1)
    expect(res.counts.byType.whiteboard).toBe(1)
    expect(res.counts.byType.meeting).toBe(1)
    expect(res.counts.byType.knowledge).toBe(1)
    expect(res.counts.byType.artifact).toBe(0)
  })

  test('updated filter supports today, Nh, Nd, Nw and excludes items with unknown timestamp', () => {
    const cutoffToday = parseUpdatedCutoff('today', NOW)
    expect(cutoffToday).toBe(new Date(2026, 11, 3, 0, 0, 0).getTime())

    const last24h = applyLibraryFilter(
      SAMPLE_ITEMS,
      { tokens: [{ kind: 'updated', value: '24h' }], text: '', sort: 'updated' },
      NOW,
    )
    expect(last24h.items.map((i) => i.key)).toEqual([
      'terminal:t1',
      'note:n1',
      'deck:d1',
      'whiteboard:w1',
      'meeting:m1',
      'artifact:a1',
    ])

    const last7d = applyLibraryFilter(
      SAMPLE_ITEMS,
      { tokens: [{ kind: 'updated', value: '7d' }], text: '', sort: 'updated' },
      NOW,
    )
    expect(last7d.items.map((i) => i.key)).not.toContain('skill:s1')
    expect(last7d.items.map((i) => i.key)).not.toContain('notebook:nb1')
    expect(last7d.items.map((i) => i.key)).toContain('knowledge:k1')
    expect(last7d.items.map((i) => i.key)).toContain('brief:br1')
  })

  test('sort modes: name (A-Z) and type (canonical order)', () => {
    const byName = applyLibraryFilter(SAMPLE_ITEMS, { ...INITIAL_FILTER_STATE, sort: 'name' }, NOW)
    expect(byName.items[0]!.title).toBe('Acme Security Review')
    expect(byName.items[byName.items.length - 1]!.title).toBe('Workspace Pulse')

    const byType = applyLibraryFilter(SAMPLE_ITEMS, { ...INITIAL_FILTER_STATE, sort: 'type' }, NOW)
    expect(byType.items.map((i) => i.type)).toEqual([...LIBRARY_TYPES])
  })

  test('countByType initializes every non-secret type to 0', () => {
    const empty = countByType([])
    expect(empty.all).toBe(0)
    for (const t of LIBRARY_TYPES) {
      expect(empty.byType[t]).toBe(0)
    }
  })
})

describe('omnibox suggestions & helpers', () => {
  test('suggests prefixes on empty input or prefix match', () => {
    expect(getOmniboxSuggestions({ input: '', tokens: [] }).map((s) => s.label)).toEqual([
      'type:',
      'project:',
      'updated:',
    ])
    expect(getOmniboxSuggestions({ input: 'pr', tokens: [] }).map((s) => s.label)).toEqual(['project:'])
  })

  test('suggests matching types, projects, and updated presets (including custom durations)', () => {
    const tSugs = getOmniboxSuggestions({ input: 'type:bo', tokens: [{ kind: 'type', value: 'board' }] })
    expect(tSugs).toEqual([
      { kind: 'token', token: { kind: 'type', value: 'board' }, label: 'type:board', description: 'Boards', active: true },
      { kind: 'token', token: { kind: 'type', value: 'whiteboard' }, label: 'type:whiteboard', description: 'Whiteboards', active: false },
      { kind: 'token', token: { kind: 'type', value: 'notebook' }, label: 'type:notebook', description: 'Notebooks', active: false },
    ])

    const pSugs = getOmniboxSuggestions({ input: 'project:th', tokens: [], projects: ['theuth', 'infra'] })
    expect(pSugs.map((s) => s.label)).toEqual(['project:theuth'])

    const uSugs = getOmniboxSuggestions({ input: 'updated:14d', tokens: [] })
    expect(uSugs[0]).toEqual({
      kind: 'token',
      token: { kind: 'updated', value: '14d' },
      label: 'updated:14d',
      description: 'Within 14d',
      active: false,
    })
  })

  test('fragment replacement and stripping preserve preceding free text', () => {
    expect(replaceTrailingFragment('hello ty', 'type:')).toBe('hello type:')
    expect(replaceTrailingFragment('ty', 'type:')).toBe('type:')
    expect(stripTrailingFragment('hello type:note')).toBe('hello')
    expect(stripTrailingFragment('type:note')).toBe('')
  })

  test('formatRelativeUpdated formats compact timestamps', () => {
    expect(formatRelativeUpdated(0, NOW)).toBe('—')
    expect(formatRelativeUpdated(NOW - 20_000, NOW)).toBe('just now')
    expect(formatRelativeUpdated(NOW - 5 * 60_000, NOW)).toBe('5m ago')
    expect(formatRelativeUpdated(NOW - 3 * HOUR, NOW)).toBe('3h ago')
    expect(formatRelativeUpdated(NOW - 4 * DAY, NOW)).toBe('4d ago')
    expect(formatRelativeUpdated(NOW - 45 * DAY, NOW)).toBe('1mo ago')
  })
})

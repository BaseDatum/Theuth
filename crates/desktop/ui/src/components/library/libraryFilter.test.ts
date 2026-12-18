import { FileText, Terminal } from 'lucide-react'
import { describe, expect, test } from 'vitest'
import {
  applyLibraryFilter,
  clearSubTokens,
  clearTypeTokens,
  countByType,
  deriveLibraryRegistry,
  extractCompletedTokenOnSpace,
  formatRelativeUpdated,
  formatToken,
  getOmniboxSuggestions,
  INITIAL_FILTER_STATE,
  libraryTypes,
  type LibrarySourceDescriptor,
  normalizeLibrarySub,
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
  toggleSubToken,
  toggleTypeToken,
  upsertToken,
} from './libraryFilter'
import { type LibraryRow, librarySources } from './librarySources'
import { artifactsSource } from './sources/artifacts'

const NOW = new Date(2026, 11, 3, 15, 0, 0).getTime() // 2026-12-03 15:00 local
const HOUR = 3_600_000
const DAY = 86_400_000
const noop = () => {}

const SAMPLE_ITEMS: LibraryRow[] = [
  { key: 'note:n1', id: 'n1', type: 'note', title: 'Unified Library Plan', project: 'theuth', updatedAt: NOW - 15 * 60_000, open: noop },
  { key: 'board:b1', id: 'b1', type: 'board', title: 'Release Checklist Board', project: 'q4-launch', updatedAt: NOW - 3 * DAY, open: noop },
  { key: 'whiteboard:w1', id: 'w1', type: 'whiteboard', title: 'Navigation Wireframes', project: 'theuth', updatedAt: NOW - 2 * HOUR, open: noop },
  { key: 'deck:d1', id: 'd1', type: 'deck', title: 'Workspace Pulse', updatedAt: NOW - 30 * 60_000, open: noop },
  { key: 'artifact:a1', id: 'a1', type: 'artifact', title: 'Latency Benchmark Report', project: 'infra', updatedAt: NOW - 5 * HOUR, open: noop },
  { key: 'archive:wa1', id: 'wa1', type: 'archive', title: 'Offline Web Snapshot Guide', project: 'infra', updatedAt: NOW - 4 * DAY, open: noop },
  { key: 'knowledge:k1', id: 'k1', type: 'knowledge', title: 'Library Architecture Decision', project: 'theuth', updatedAt: NOW - 6 * DAY, open: noop },
  { key: 'skill:s1', id: 's1', type: 'skill', title: 'release-cut', updatedAt: 0, open: noop },
  { key: 'terminal:t1', id: 't1', type: 'terminal', sub: 'live', title: 'mac-studio — zsh', updatedAt: NOW - 10 * 60_000, open: noop },
  { key: 'notebook:nb1', id: 'nb1', type: 'notebook', title: 'Onboarding Research', project: 'q4-launch', updatedAt: NOW - 12 * DAY, open: noop },
  { key: 'ask:ask1', id: 'ask1', type: 'ask', title: 'Compare cold start latency', updatedAt: NOW - 40 * DAY, open: noop },
  { key: 'meeting:m1', id: 'm1', type: 'meeting', title: 'Design Critique', project: 'theuth', updatedAt: NOW - 4 * HOUR, open: noop },
  { key: 'brief:br1', id: 'br1', type: 'brief', title: 'Acme Security Review', updatedAt: NOW - 2 * DAY, open: noop },
]

describe('secrets exclusion', () => {
  test('no registered source in librarySources has type secret or secrets', () => {
    for (const src of librarySources) {
      const t = src.type.trim().toLowerCase()
      expect(t).not.toBe('secret')
      expect(t).not.toBe('secrets')
      for (const alias of src.aliases ?? []) {
        const a = alias.trim().toLowerCase()
        expect(a).not.toBe('secret')
        expect(a).not.toBe('secrets')
      }
    }
  })

  test('libraryTypes() never includes secret or secrets and deriveLibraryRegistry strips them', () => {
    expect(libraryTypes().includes('secret')).toBe(false)
    expect(libraryTypes().includes('secrets')).toBe(false)

    const fakeSecretSources: LibrarySourceDescriptor[] = [
      ...librarySources,
      { type: 'secret', label: 'Secrets', icon: FileText, aliases: ['secrets'] },
      { type: 'secrets', label: 'Secrets', icon: FileText },
    ]
    const reg = deriveLibraryRegistry(fakeSecretSources)
    expect(reg.types.includes('secret')).toBe(false)
    expect(reg.types.includes('secrets')).toBe(false)
    expect(normalizeLibraryType('secret', reg)).toBeNull()
    expect(normalizeLibraryType('secrets', reg)).toBeNull()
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

describe('registry derivation and multi-source type merging', () => {
  test('two sources sharing type "terminal" merge into one chip with combined counts and unioned subTypes', () => {
    const fakeTerminalHistorySource: LibrarySourceDescriptor = {
      type: 'terminal',
      label: 'Terminals',
      icon: Terminal,
      subTypes: [{ value: 'history', label: 'History' }],
    }

    const merged = deriveLibraryRegistry([...librarySources, fakeTerminalHistorySource])

    // Only one 'terminal' chip is emitted — no duplicate entry.
    expect(merged.types.filter((t) => t === 'terminal')).toHaveLength(1)
    expect(merged.types).toEqual(libraryTypes())

    // Merged subTypes contain live, node, and history without duplicates.
    expect(merged.metaByType.terminal?.subTypes.map((s) => s.value)).toEqual(['live', 'node', 'history'])
    expect(normalizeLibrarySub('live', merged)).toBe('live')
    expect(normalizeLibrarySub('history', merged)).toBe('history')
    expect(parseSingleToken('sub:history', merged)).toEqual({ kind: 'sub', value: 'history' })

    const liveRow: LibraryRow = {
      key: 'terminal:session:local:1',
      id: 'local:1',
      type: 'terminal',
      sub: 'live',
      title: 'local — zsh',
      updatedAt: NOW - 5 * 60_000,
      open: noop,
    }
    const historyRow: LibraryRow = {
      key: 'terminal:history:h1',
      id: 'h1',
      type: 'terminal',
      sub: 'history',
      title: 'build server — bash',
      updatedAt: NOW - 2 * HOUR,
      open: noop,
    }
    const noteRow = SAMPLE_ITEMS[0]!

    // Combined count under the single 'terminal' chip.
    const allRes = applyLibraryFilter([liveRow, historyRow, noteRow], INITIAL_FILTER_STATE, NOW, merged)
    expect(allRes.counts.all).toBe(3)
    expect(allRes.counts.byType.terminal).toBe(2)
    expect(allRes.counts.byType.note).toBe(1)

    // Filtering by type:terminal + sub:history returns only the history row while keeping terminal count = 2.
    const histRes = applyLibraryFilter(
      [liveRow, historyRow, noteRow],
      {
        tokens: [
          { kind: 'type', value: 'terminal' },
          { kind: 'sub', value: 'history' },
        ],
        text: '',
        sort: 'updated',
      },
      NOW,
      merged,
    )
    expect(histRes.items.map((r) => r.id)).toEqual(['h1'])
    expect(histRes.counts.byType.terminal).toBe(2)
    expect(histRes.counts.bySub.live).toBe(1)
    expect(histRes.counts.bySub.history).toBe(1)

    // Omnibox `sub:` suggestions automatically include `sub:history`.
    const subSugs = getOmniboxSuggestions({
      input: 'sub:',
      tokens: [{ kind: 'type', value: 'terminal' }],
      registry: merged,
    })
    expect(subSugs.map((s) => s.label)).toEqual(['sub:live', 'sub:node', 'sub:history'])
  })

  test('adding a new source automatically derives its chip, count, type: suggestion, and sub: filter', () => {
    const snippetSource: LibrarySourceDescriptor = {
      type: 'snippet',
      label: 'Snippets',
      singular: 'Snippet',
      icon: FileText,
      subTypes: [{ value: 'shell', label: 'Shell' }],
    }
    const reg = deriveLibraryRegistry([...librarySources, snippetSource])

    expect(reg.types).toContain('snippet')
    expect(normalizeLibraryType('snippet', reg)).toBe('snippet')
    expect(normalizeLibraryType('snippets', reg)).toBe('snippet')
    expect(parseSingleToken('sub:shell', reg)).toEqual({ kind: 'sub', value: 'shell' })

    const sugs = getOmniboxSuggestions({ input: 'type:sn', tokens: [], registry: reg })
    expect(sugs.map((s) => s.label)).toEqual(['type:snippet'])

    const snippetRow: LibraryRow = {
      id: 'sn1',
      type: 'snippet',
      sub: 'shell',
      title: 'Restart worker',
      updatedAt: NOW,
      open: noop,
    }
    const res = applyLibraryFilter([snippetRow], INITIAL_FILTER_STATE, NOW, reg)
    expect(res.counts.byType.snippet).toBe(1)
  })
})

describe('artifact sub-types', () => {
  // Wire spellings of `Kind` in crates/artifact/src/lib.rs (`Kind::as_str`).
  const KINDS = ['markdown', 'text', 'csv', 'image', 'video', 'audio', 'svg', 'pdf', 'typst', 'html', 'app', 'archive', 'mermaid', 'model', 'scene', 'file']

  test('artifactsSource declares one labelled sub-type per artifact kind, values unique', () => {
    const subs = artifactsSource.subTypes ?? []
    expect(subs.map((s) => s.value).sort()).toEqual([...KINDS].sort())
    expect(new Set(subs.map((s) => s.value)).size).toBe(subs.length)
    for (const s of subs) expect(s.label.trim()).not.toBe('')
    expect(subs.find((s) => s.value === 'pdf')?.label).toBe('PDF')
  })

  test('the default registry derives the artifact sub-types from artifactsSource', () => {
    const reg = deriveLibraryRegistry(librarySources)
    expect(reg.metaByType.artifact?.subTypes).toEqual(
      (artifactsSource.subTypes ?? []).map((s) => ({ value: s.value.toLowerCase(), label: s.label })),
    )
    for (const k of KINDS) expect(parseSingleToken(`sub:${k}`, reg)).toEqual({ kind: 'sub', value: k })
    expect(parseSingleToken('sub:PDF', reg)).toEqual({ kind: 'sub', value: 'pdf' })
    expect(parseSingleToken('sub:nonsense', reg)).toBeNull()
  })

  test('sub:pdf keeps only artifact rows whose sub is pdf and counts every kind present', () => {
    const art = (id: string, sub: string): LibraryRow => ({ key: `artifact:${id}`, id, type: 'artifact', sub, title: id, updatedAt: NOW, open: noop })
    const items = [art('a', 'pdf'), art('b', 'image'), art('c', 'markdown'), art('d', 'pdf')]
    const tokens = [{ kind: 'type' as const, value: 'artifact' }, { kind: 'sub' as const, value: 'pdf' }]
    const res = applyLibraryFilter(items, { ...INITIAL_FILTER_STATE, tokens }, NOW)
    expect(res.items.map((r) => r.id).sort()).toEqual(['a', 'd'])
    expect(res.counts.bySub).toEqual({ pdf: 2, image: 1, markdown: 1 })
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

  test('parseSingleToken parses type, sub, project (including quoted), and updated tokens', () => {
    expect(parseSingleToken('type:meeting')).toEqual({ kind: 'type', value: 'meeting' })
    expect(parseSingleToken('sub:live')).toEqual({ kind: 'sub', value: 'live' })
    expect(parseSingleToken('sub:bogus')).toBeNull()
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
    expect(extractCompletedTokenOnSpace('sub:live ')).toEqual({
      token: { kind: 'sub', value: 'live' },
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
  test('type and sub tokens are multi-select and deduplicated; project and updated are single-valued', () => {
    let tokens = upsertToken([], { kind: 'type', value: 'note' })
    tokens = upsertToken(tokens, { kind: 'type', value: 'meeting' })
    tokens = upsertToken(tokens, { kind: 'type', value: 'note' }) // dedup
    tokens = upsertToken(tokens, { kind: 'sub', value: 'live' })
    tokens = upsertToken(tokens, { kind: 'sub', value: 'live' }) // dedup
    tokens = upsertToken(tokens, { kind: 'project', value: 'theuth' })
    tokens = upsertToken(tokens, { kind: 'project', value: 'infra' }) // replaces
    tokens = upsertToken(tokens, { kind: 'updated', value: '7d' })
    tokens = upsertToken(tokens, { kind: 'updated', value: '24h' }) // replaces

    expect(tokens).toEqual([
      { kind: 'type', value: 'note' },
      { kind: 'type', value: 'meeting' },
      { kind: 'sub', value: 'live' },
      { kind: 'project', value: 'infra' },
      { kind: 'updated', value: '24h' },
    ])

    const values = readFilterValues(tokens)
    expect([...values.types]).toEqual(['note', 'meeting'])
    expect([...values.subs]).toEqual(['live'])
    expect(values.project).toBe('infra')
    expect(values.updated).toBe('24h')
  })

  test('chip toggles, All clear, select sync, and removeTokenAt stay consistent', () => {
    let tokens = toggleTypeToken([], 'note')
    tokens = toggleTypeToken(tokens, 'deck')
    expect(readFilterValues(tokens).types).toEqual(new Set(['note', 'deck']))

    tokens = toggleTypeToken(tokens, 'note')
    expect(readFilterValues(tokens).types).toEqual(new Set(['deck']))

    tokens = toggleSubToken(tokens, 'live')
    expect(readFilterValues(tokens).subs).toEqual(new Set(['live']))
    tokens = clearSubTokens(tokens)
    expect(readFilterValues(tokens).subs).toEqual(new Set())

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
    // Skill with updatedAt = 0 sorts last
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
    expect(byType.items.map((i) => i.type)).toEqual([...libraryTypes()])
  })

  test('countByType initializes every non-secret type to 0', () => {
    const empty = countByType([])
    expect(empty.all).toBe(0)
    for (const t of libraryTypes()) {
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
    expect(getOmniboxSuggestions({ input: 'su', tokens: [] }).map((s) => s.label)).toEqual(['sub:'])
    // When a type with subTypes (e.g. terminal) is selected, empty input also offers `sub:`
    expect(
      getOmniboxSuggestions({ input: '', tokens: [{ kind: 'type', value: 'terminal' }] }).map((s) => s.label),
    ).toEqual(['type:', 'sub:', 'project:', 'updated:'])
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

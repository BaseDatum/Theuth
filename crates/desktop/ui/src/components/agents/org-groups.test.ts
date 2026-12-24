import '../settings/test-dom'
import { beforeEach, describe, expect, test } from 'vitest'
import type { RemoteAgent } from '@/components/tasks/home'
import { AGENTS } from '@/components/tasks/mock'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import {
  ERR_ORG_CONTROL_CHARS,
  ERR_ORG_TOO_LONG,
  ORG_COLLAPSED_KEY,
  ORG_MAX_CHARS,
  UNGROUPED_KEY,
  UNGROUPED_LABEL,
  distinctOrgs,
  flattenGroupRows,
  groupNodesByOrg,
  hasAnyOrg,
  loadCollapsedOrgs,
  nodeOrg,
  normalizeOrg,
  orgError,
  orgKey,
  saveCollapsedOrgs,
  toggleCollapsedOrg,
} from './org-groups'

const BASE = AGENTS[0]!

const local = (name: string, opts: { reports_to?: string; org?: string | null; title?: string } = {}): AgentSummary => ({
  ...BASE,
  file: {
    ...BASE.file,
    name,
    title: opts.title ?? name,
    reports_to: opts.reports_to ?? 'theuth',
    ...(opts.org !== undefined ? { org: opts.org } : {}),
  },
  desk: null,
  open_tasks: 0,
})

const remote = (
  engine: string,
  name: string,
  opts: { reportsTo?: string; org?: string | null; engineName?: string } = {},
): RemoteAgent => ({
  key: `${engine}/${name}`,
  engine,
  name,
  title: name,
  engineName: opts.engineName ?? engine,
  reportsTo: opts.reportsTo ?? 'theuth',
  ...(opts.org !== undefined ? { org: opts.org } : {}),
  status: 'idle',
  open: 0,
  subtitle: `agents/${name}.md · only on ${opts.engineName ?? engine}`,
})

describe('normalizeOrg & orgKey', () => {
  test('trims whitespace and turns blank/null/undefined into null or UNGROUPED_KEY', () => {
    expect(normalizeOrg('  4aDay  ')).toBe('4aDay')
    expect(normalizeOrg('GSC')).toBe('GSC')
    expect(normalizeOrg('')).toBeNull()
    expect(normalizeOrg('   \t\n  ')).toBeNull()
    expect(normalizeOrg(null)).toBeNull()
    expect(normalizeOrg(undefined)).toBeNull()

    expect(orgKey('  4aDay  ')).toBe('4aday')
    expect(orgKey('GSC')).toBe('gsc')
    expect(orgKey('')).toBe(UNGROUPED_KEY)
    expect(orgKey('   ')).toBe(UNGROUPED_KEY)
    expect(orgKey(null)).toBe(UNGROUPED_KEY)
    expect(orgKey(undefined)).toBe(UNGROUPED_KEY)
  })
})

describe('orgError', () => {
  test('accepts empty, normal, Unicode, and 64-scalar names', () => {
    expect(orgError(undefined)).toBeNull()
    expect(orgError(null)).toBeNull()
    expect(orgError('')).toBeNull()
    expect(orgError('   ')).toBeNull()
    expect(orgError('4aDay')).toBeNull()
    expect(orgError('GSC · Europe')).toBeNull()
    // Astral-plane scalar (U+1D538, two UTF-16 units) counts once, as in Rust's `chars().count()`.
    expect(orgError('\u{1D538}'.repeat(ORG_MAX_CHARS))).toBeNull()
    expect(orgError('a'.repeat(ORG_MAX_CHARS))).toBeNull()
  })

  test('rejects control characters and names exceeding ORG_MAX_CHARS scalars', () => {
    expect(orgError('foo\nbar')).toBe(ERR_ORG_CONTROL_CHARS)
    expect(orgError('foo\tbar')).toBe(ERR_ORG_CONTROL_CHARS)
    expect(orgError('foo\u0000bar')).toBe(ERR_ORG_CONTROL_CHARS)
    expect(orgError('foo\u007fbar')).toBe(ERR_ORG_CONTROL_CHARS)
    expect(orgError('foo\u0085bar')).toBe(ERR_ORG_CONTROL_CHARS)

    expect(orgError('a'.repeat(ORG_MAX_CHARS + 1))).toBe(ERR_ORG_TOO_LONG)
    expect(orgError('\u{1D538}'.repeat(ORG_MAX_CHARS + 1))).toBe(ERR_ORG_TOO_LONG)
  })
})

describe('hasAnyOrg & distinctOrgs', () => {
  test('hasAnyOrg detects org on local or remote agents and ignores blanks', () => {
    const plain = [local('theuth', { reports_to: '' }), local('ops', { org: '   ' })]
    expect(hasAnyOrg(plain)).toBe(false)
    expect(hasAnyOrg(plain, [remote('X', 'ops', { org: null })])).toBe(false)
    expect(hasAnyOrg([...plain, local('gsc-eng', { org: 'GSC' })])).toBe(true)
    expect(hasAnyOrg(plain, [remote('X', 'gsc-eng', { org: 'GSC' })])).toBe(true)
  })

  test('distinctOrgs deduplicates case-insensitively using deterministic canonical label and sorts alphabetically', () => {
    const agents = [
      local('a', { org: 'gsc' }),
      local('b', { org: 'GSC' }),
      local('c', { org: '4aday' }),
      local('d', { org: '  4aDay  ' }),
      local('e', { org: null }),
    ]
    const remotes = [remote('X', 'f', { org: 'zeta' }), remote('X', 'g', { org: 'Zeta' })]
    expect(distinctOrgs(agents, remotes)).toEqual(['4aDay', 'GSC', 'Zeta'])
  })
})

describe('groupNodesByOrg & flattenGroupRows', () => {
  test('Trae scenario: 4aDay (cos-4aday -> eng-4aday), GSC, and final Ungrouped (theuth + usage-watch)', () => {
    const agents = [
      local('usage-watch', { reports_to: 'theuth' }),
      local('eng-4aday', { reports_to: 'cos-4aday', org: '4aDay' }),
      local('gsc-ops', { reports_to: 'theuth', org: 'GSC' }),
      local('theuth', { reports_to: '' }),
      local('cos-4aday', { reports_to: 'theuth', org: '4aDay' }),
    ]
    const groups = groupNodesByOrg(agents, [], 'mac-1')
    expect(groups.map((g) => [g.key, g.label, g.isUngrouped, g.count])).toEqual([
      ['4aday', '4aDay', false, 2],
      ['gsc', 'GSC', false, 1],
      [UNGROUPED_KEY, UNGROUPED_LABEL, true, 2],
    ])

    // 4aDay: cos-4aday reports to theuth (cross-org) so sits at depth 0; eng-4aday nests at depth 1 under cos-4aday.
    const fourADay = flattenGroupRows(groups[0]!.nodes)
    expect(fourADay.map((r) => [r.node.name, r.depth, nodeOrg(r.node)])).toEqual([
      ['cos-4aday', 0, '4aDay'],
      ['eng-4aday', 1, '4aDay'],
    ])

    // Ungrouped: local theuth first at depth 0, usage-watch nested under theuth at depth 1.
    const ungrouped = flattenGroupRows(groups[2]!.nodes)
    expect(ungrouped.map((r) => [r.node.name, r.depth, nodeOrg(r.node)])).toEqual([
      ['theuth', 0, null],
      ['usage-watch', 1, null],
    ])
  })

  test('cycle inside an org terminates without infinite loop and preserves every agent in count', () => {
    const agents = [
      local('alpha', { reports_to: 'beta', org: 'LoopCo' }),
      local('beta', { reports_to: 'alpha', org: 'LoopCo' }),
      local('gamma', { reports_to: 'alpha', org: 'LoopCo' }),
    ]
    const groups = groupNodesByOrg(agents)
    expect(groups).toHaveLength(1)
    expect(groups[0]!.count).toBe(3)
    const rows = flattenGroupRows(groups[0]!.nodes)
    expect(rows.map((r) => [r.node.name, r.depth])).toEqual([
      ['alpha', 0],
      ['gamma', 1],
      ['beta', 0],
    ])
  })

  test('remote agents group into matching orgs alongside local agents with intra-org remote hierarchy', () => {
    const agents = [local('cos-4aday', { reports_to: 'theuth', org: '4aDay' })]
    const remotes = [
      remote('X', 'lead', { reportsTo: 'theuth', org: '4aday', engineName: 'xeus' }),
      remote('X', 'worker', { reportsTo: 'lead', org: '4aDay', engineName: 'xeus' }),
      remote('X', 'solo', { reportsTo: 'theuth', org: 'GSC', engineName: 'xeus' }),
    ]
    const groups = groupNodesByOrg(agents, remotes, 'mac-1')
    expect(groups.map((g) => [g.key, g.label, g.count])).toEqual([
      ['4aday', '4aDay', 3],
      ['gsc', 'GSC', 1],
    ])
    expect(flattenGroupRows(groups[0]!.nodes).map((r) => [r.node.key, r.depth, nodeOrg(r.node)])).toEqual([
      ['cos-4aday', 0, '4aDay'],
      ['X/lead', 0, '4aday'],
      ['X/worker', 1, '4aDay'],
    ])
  })

  test('omits Ungrouped when every agent carries an org tag', () => {
    const agents = [local('a', { org: 'Alpha' }), local('b', { org: 'Beta' })]
    const groups = groupNodesByOrg(agents)
    expect(groups.map((g) => g.label)).toEqual(['Alpha', 'Beta'])
    expect(groups.some((g) => g.isUngrouped)).toBe(false)
  })

  test('count counts all descendants across deep trees, not only top-level roots', () => {
    const agents = [
      local('ceo', { reports_to: 'theuth', org: 'Acme' }),
      local('vp', { reports_to: 'ceo', org: 'Acme' }),
      local('ic', { reports_to: 'vp', org: 'Acme' }),
    ]
    const groups = groupNodesByOrg(agents)
    expect(groups).toHaveLength(1)
    expect(groups[0]!.nodes).toHaveLength(1)
    expect(groups[0]!.count).toBe(3)
    expect(flattenGroupRows(groups[0]!.nodes).map((r) => [r.node.name, r.depth])).toEqual([
      ['ceo', 0],
      ['vp', 1],
      ['ic', 2],
    ])
  })
})

describe('collapse persistence helpers', () => {
  beforeEach(() => {
    localStorage.clear()
  })

  test('loadCollapsedOrgs / saveCollapsedOrgs / toggleCollapsedOrg round-trip cleanly', () => {
    expect([...loadCollapsedOrgs()]).toEqual([])
    const s1 = toggleCollapsedOrg(loadCollapsedOrgs(), 'gsc')
    const s2 = toggleCollapsedOrg(s1, '4aday')
    saveCollapsedOrgs(s2)
    expect(localStorage.getItem(ORG_COLLAPSED_KEY)).toBe('["4aday","gsc"]')
    expect([...loadCollapsedOrgs()].sort()).toEqual(['4aday', 'gsc'])

    const s3 = toggleCollapsedOrg(s2, 'gsc')
    expect([...s3]).toEqual(['4aday'])
    // Pure: previous Set is untouched.
    expect([...s2].sort()).toEqual(['4aday', 'gsc'])
  })

  test('loadCollapsedOrgs fails safe on corrupt JSON or non-array payloads', () => {
    localStorage.setItem(ORG_COLLAPSED_KEY, '{not valid json')
    expect([...loadCollapsedOrgs()]).toEqual([])

    localStorage.setItem(ORG_COLLAPSED_KEY, JSON.stringify({ gsc: true }))
    expect([...loadCollapsedOrgs()]).toEqual([])

    localStorage.setItem(ORG_COLLAPSED_KEY, JSON.stringify(['4aday', 123, null, 'gsc']))
    expect([...loadCollapsedOrgs()].sort()).toEqual(['4aday', 'gsc'])
  })
})

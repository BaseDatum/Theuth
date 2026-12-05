import { expect, test } from 'vitest'
import { FIXTURE_NOW, LINEAGE, makeArtifacts } from '@/dev/artifacts-data'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { groupArtifacts } from './artifactGroups'

const all = makeArtifacts()
const art = (n: number, over: Partial<Artifact> = {}): Artifact => ({ ...all[0]!, id: `x${n}`, call_id: `x${n}`, name: `n${n}.md`, title: `n${n}`, version: 1, created_at: n, ...over })
const at = (y: number, mo: number, d: number, h = 0, mi = 0, s = 0) => Math.floor(new Date(y, mo, d, h, mi, s).getTime() / 1000)

test('2,000 artifacts: 50 versions of one name are one row with versions 50; every name is one row', () => {
  const g = groupArtifacts(all, FIXTURE_NOW)
  const rows = g.days.flatMap((d) => d.rows)
  expect(g.total).toBe(2000)
  expect(g.names).toBe(1301)
  expect(rows).toHaveLength(1301)
  expect(new Set(rows.map((r) => r.name)).size).toBe(1301)
  const lineage = rows.filter((r) => r.name === LINEAGE)
  expect(lineage).toHaveLength(1)
  expect(lineage[0]!.versions).toBe(50)
  expect(lineage[0]!.head.version).toBe(50)
  expect(`v${lineage[0]!.versions}`).toBe('v50')
  // Names with two versions chip at 2, the rest carry none.
  expect(rows.filter((r) => r.versions === 2)).toHaveLength(650)
  expect(rows.filter((r) => r.versions === 1)).toHaveLength(650)
})

test('names are newest first by their newest version, across day headers', () => {
  const rows = groupArtifacts(all, FIXTURE_NOW).days.flatMap((d) => d.rows)
  const heads = new Map<string, Artifact>()
  for (const a of all) {
    const h = heads.get(a.name)
    if (!h || a.version > h.version) heads.set(a.name, a)
  }
  const expected = [...heads.values()].sort((x, y) => y.created_at - x.created_at).map((a) => a.name)
  expect(rows.map((r) => r.name)).toEqual(expected)
  expect(rows[0]!.name).toBe(LINEAGE)
})

test('newest is the single newest artifact, the head of the newest name', () => {
  const g = groupArtifacts(all, FIXTURE_NOW)
  expect(g.newest).toBe(all.at(-1))
  expect(g.newest!.name).toBe(LINEAGE)
  expect(g.newest!.version).toBe(50)
  // Input order does not matter.
  expect(groupArtifacts([...all].reverse(), FIXTURE_NOW).newest!.call_id).toBe(all.at(-1)!.call_id)
})

test('day headers follow the local calendar day of the newest version, across the midnight boundary', () => {
  const now = new Date(2026, 11, 5, 10, 0, 0).getTime()
  const list = [
    art(1, { created_at: at(2026, 11, 5, 9, 59) }),
    art(2, { created_at: at(2026, 11, 5, 0, 0, 0) }), // the first second of today
    art(3, { created_at: at(2026, 11, 4, 23, 59, 59) }), // the last second of yesterday
    art(4, { created_at: at(2026, 11, 4, 0, 0, 0) }),
    art(5, { created_at: at(2026, 11, 3, 23, 59, 59) }),
    art(6, { created_at: at(2026, 10, 28, 0, 0, 0) }), // exactly seven days before today's start
    art(7, { created_at: at(2026, 10, 27, 23, 59, 59) }),
    art(8, { created_at: at(2026, 0, 1) }),
  ]
  const g = groupArtifacts(list, now)
  expect(g.days.map((d) => [d.label, d.rows.map((r) => r.name)])).toEqual([
    ['Today', ['n1.md', 'n2.md']],
    ['Yesterday', ['n3.md', 'n4.md']],
    ['Previous 7 days', ['n5.md', 'n6.md']],
    ['Older', ['n7.md', 'n8.md']],
  ])
  // A name's day is its newest version's: an old v1 does not pull the row down.
  const lineage = [art(9, { name: 'a.md', title: 'a', version: 1, created_at: at(2026, 10, 1) }), art(10, { name: 'a.md', title: 'a', version: 2, created_at: at(2026, 11, 5, 8) })]
  expect(groupArtifacts(lineage, now).days.map((d) => d.label)).toEqual(['Today'])
})

test('days with nothing in them are left out', () => {
  const now = new Date(2026, 11, 5, 10, 0, 0).getTime()
  const g = groupArtifacts([art(1, { created_at: at(2026, 11, 5, 9) }), art(2, { created_at: at(2026, 5, 1) })], now)
  expect(g.days.map((d) => d.label)).toEqual(['Today', 'Older'])
})

test('the filter narrows rows by name or title, case-insensitively; counts and newest stay the session\'s', () => {
  const g = groupArtifacts(all, FIXTURE_NOW, 'WEEKLY')
  expect(g.days.flatMap((d) => d.rows).map((r) => r.name)).toEqual([LINEAGE])
  expect(g.days.flatMap((d) => d.rows)[0]!.versions).toBe(50)
  expect(g.names).toBe(1301)
  expect(g.total).toBe(2000)
  expect(g.newest).toBe(all.at(-1))
  // A substring, trimmed: `doc-129` is also in doc-1290..doc-1299, 11 names.
  expect(groupArtifacts(all, FIXTURE_NOW, ' doc-129 ').days.flatMap((d) => d.rows)).toHaveLength(11)
  expect(groupArtifacts(all, FIXTURE_NOW, 'no-such-artifact').days).toEqual([])
  expect(groupArtifacts(all, FIXTURE_NOW, '   ').days.flatMap((d) => d.rows)).toHaveLength(1301)
})

test('an empty list has nothing', () => {
  expect(groupArtifacts([], FIXTURE_NOW)).toEqual({ newest: null, days: [], names: 0, total: 0 })
})

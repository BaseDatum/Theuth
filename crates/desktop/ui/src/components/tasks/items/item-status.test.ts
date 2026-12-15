import { expect, test } from 'vitest'
import type { Item, ItemCounts, ItemStatus } from '@/rpc/bindings/method.tasks.output'
import { ITEM_STATUS, SEGMENTS, countLine, segments, splitItems, tint } from './item-status'

const counts = (c: Partial<ItemCounts> = {}): ItemCounts => ({ backlog: 0, todo: 0, doing: 0, review: 0, blocked: 0, done: 0, cancelled: 0, ...c })
const item = (name: string, status: ItemStatus, o: Partial<Item> = {}): Item => ({
  id: name,
  key: null,
  name,
  outcome: '',
  owner: { type: 'user' },
  project: null,
  is_upkeep: false,
  created_ms: 0,
  closed_ms: null,
  status,
  counts: counts(),
  waiting_on_you: [],
  cross_item_edges: [],
  depends_on: [],
  blocks: [],
  tasks: [],
  events: [],
  ...o,
})

test('the status table: the six engine statuses, distinct waiting vs blocked labels and theme-token colours', () => {
  expect(Object.keys(ITEM_STATUS).sort()).toEqual(['blocked', 'done', 'in_review', 'moving', 'ready', 'waiting'])
  expect(ITEM_STATUS.moving).toMatchObject({ label: 'Moving', colour: 'var(--status-success-fg)' })
  expect(ITEM_STATUS.in_review).toMatchObject({ label: 'In review', colour: 'var(--status-info-fg)' })
  expect(ITEM_STATUS.waiting).toMatchObject({ label: 'Waiting', colour: 'var(--status-warning-fg)' })
  expect(ITEM_STATUS.blocked).toMatchObject({ label: 'Blocked', colour: 'var(--status-danger-fg)' })
  expect(ITEM_STATUS.waiting.colour).not.toBe(ITEM_STATUS.blocked.colour)
  expect(ITEM_STATUS.waiting.label).not.toBe(ITEM_STATUS.blocked.label)
  expect(ITEM_STATUS.ready).toMatchObject({ label: 'Ready', colour: 'var(--muted-foreground)' })
  expect(ITEM_STATUS.done.label).toBe('Done')
  expect(ITEM_STATUS.done.colour).toBe('var(--fg-tertiary)')
})

test('the bar draws doing, review, blocked, ready in that order with theme-token colours', () => {
  expect(SEGMENTS.map((s) => [s.key, s.colour])).toEqual([
    ['doing', 'var(--status-success-fg)'],
    ['review', 'var(--status-info-fg)'],
    ['blocked', 'var(--status-warning-fg)'],
    ['todo', 'var(--fg-tertiary)'],
  ])
})

test('segments: percent of the four drawn states, zero ones omitted, in bar order', () => {
  expect(segments(counts({ doing: 2, review: 1, blocked: 3, todo: 4 }))).toEqual([
    { key: 'doing', count: 2, pct: 20 },
    { key: 'review', count: 1, pct: 10 },
    { key: 'blocked', count: 3, pct: 30 },
    { key: 'todo', count: 4, pct: 40 },
  ])
  expect(segments(counts({ blocked: 1, todo: 3 }))).toEqual([
    { key: 'blocked', count: 1, pct: 25 },
    { key: 'todo', count: 3, pct: 75 },
  ])
})

test('segments: backlog, done and cancelled are not part of the bar or its total', () => {
  expect(segments(counts({ doing: 1, backlog: 9, done: 9, cancelled: 9 }))).toEqual([{ key: 'doing', count: 1, pct: 100 }])
})

test('segments: an item with nothing to draw gives no segments', () => {
  expect(segments(counts())).toEqual([])
  expect(segments(counts({ done: 4 }))).toEqual([])
})

test('countLine: the mock wording, ready is todo', () => {
  expect(countLine(counts({ doing: 2, review: 1, blocked: 3, todo: 4 }))).toBe('2 doing · 1 review · 3 blocked · 4 ready')
  expect(countLine(counts())).toBe('0 doing · 0 review · 0 blocked · 0 ready')
  expect(countLine(counts({ todo: 5, backlog: 7 }))).toBe('0 doing · 0 review · 0 blocked · 5 ready')
})

test('splitItems: Upkeep last among the open ones, the engine order otherwise kept', () => {
  const upkeep = item('Upkeep', 'ready', { is_upkeep: true })
  const { open, done } = splitItems([upkeep, item('A', 'moving'), item('B', 'waiting'), item('C', 'in_review')])
  expect(open.map((i) => i.name)).toEqual(['A', 'B', 'C', 'Upkeep'])
  expect(done).toEqual([])
})

test('splitItems: done items fold apart, in order', () => {
  const { open, done } = splitItems([item('A', 'done'), item('B', 'moving'), item('C', 'done'), item('D', 'ready')])
  expect(open.map((i) => i.name)).toEqual(['B', 'D'])
  expect(done.map((i) => i.name)).toEqual(['A', 'C'])
})

test('splitItems: Upkeep is never in the done fold, whatever status it carries', () => {
  const { open, done } = splitItems([item('Upkeep', 'done', { is_upkeep: true }), item('A', 'done'), item('B', 'moving')])
  expect(open.map((i) => i.name)).toEqual(['B', 'Upkeep'])
  expect(done.map((i) => i.name)).toEqual(['A'])
})

test('splitItems: nothing in, nothing out', () => {
  expect(splitItems([])).toEqual({ open: [], done: [] })
})

test('tint is a token mixed into transparent, never a literal', () => {
  expect(tint(ITEM_STATUS.waiting.colour, 12)).toBe('color-mix(in srgb, var(--status-warning-fg) 12%, transparent)')
})

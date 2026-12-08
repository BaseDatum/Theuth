import { describe, expect, it } from 'vitest'
import { counts, item } from './item.fixtures'
import { edgeWidth, ITEM_H, ITEM_W, itemEdges, layoutItems, pillWidth, progress } from './item-layout'

const box = (l: ReturnType<typeof layoutItems>, id: string) => l.boxes.find((b) => b.id === id)!
const nums = (path: string) => path.match(/-?\d+(?:\.\d+)?/g)!.map(Number)
/** Where an arrow ends: the last point of its path. */
const end = (path: string) => nums(path).slice(-2) as [number, number]
const edge = (l: ReturnType<typeof layoutItems>, from: string, to: string) => l.edges.find((e) => e.from === from && e.to === to)!

describe('pillWidth', () => {
  // The arrow label is 12 px semibold: a digit is about 7.2 px wide.
  const DIGIT = 7.2

  it('a 3-digit count fits its pill, with room on both sides', () => {
    for (const text of ['100', '999', '1234', '12345']) expect(pillWidth(text)).toBeGreaterThanOrEqual(text.length * DIGIT + 8)
  })

  it('grows with the digits and never shrinks below the one-digit pill', () => {
    const w = ['1', '12', '123', '1234', '12345'].map(pillWidth)
    for (let i = 1; i < w.length; i++) expect(w[i]!).toBeGreaterThan(w[i - 1]!)
    expect(pillWidth('7')).toBe(pillWidth('1'))
    expect(pillWidth('1')).toBe(22)
  })
})

describe('edgeWidth', () => {
  it('grows with the count and stops at a ceiling', () => {
    const w = Array.from({ length: 40 }, (_, i) => edgeWidth(i + 1))
    for (let i = 1; i < w.length; i++) expect(w[i]!).toBeGreaterThanOrEqual(w[i - 1]!)
    expect(edgeWidth(3)).toBeGreaterThan(edgeWidth(1))
    expect(edgeWidth(1000)).toBe(edgeWidth(10_000))
    expect(edgeWidth(1000)).toBeLessThanOrEqual(8)
  })

  it('never draws a hairline: a zero or negative count is still the thinnest visible stroke', () => {
    expect(edgeWidth(0)).toBe(edgeWidth(1))
    expect(edgeWidth(-4)).toBe(edgeWidth(1))
    expect(edgeWidth(1)).toBeGreaterThanOrEqual(1.5)
  })
})

describe('progress', () => {
  it('is done over every task that can still be done: cancelled ones do not count', () => {
    expect(progress(counts({ done: 3, doing: 1, todo: 2, blocked: 1, backlog: 1, cancelled: 5 }))).toEqual({ done: 3, total: 8, pct: 37.5 })
  })
  it('an item with no tasks is 0 of 0, not NaN', () => {
    expect(progress(counts())).toEqual({ done: 0, total: 0, pct: 0 })
  })
})

describe('itemEdges', () => {
  it('points the arrow from the blocker item to the item that waits (dependency first)', () => {
    const items = [item('a', 'A', { waitsOn: [['b', 2]] }), item('b', 'B')]
    expect(itemEdges(items)).toEqual([{ from: 'b', to: 'a', count: 2 }])
  })

  it('counts a pair once, and keeps the larger count when two reports disagree', () => {
    const items = [item('a', 'A', { waitsOn: [['b', 2]] }), item('a', 'A', { waitsOn: [['b', 3]] }), item('b', 'B')]
    expect(itemEdges(items)).toEqual([{ from: 'b', to: 'a', count: 3 }])
  })

  it('leaves out edges to an item that is not shown (closed), self-edges and empty edges', () => {
    const items = [item('a', 'A', { waitsOn: [['gone', 1], ['a', 1], ['b', 0]] }), item('b', 'B'), item('c', 'C', { waitsOn: [['b', 1]] })]
    expect(itemEdges(items)).toEqual([{ from: 'b', to: 'c', count: 1 }])
  })
})

describe('layoutItems', () => {
  it('lays items with no edges out on a grid, as many columns as the width holds, in name order with Upkeep last', () => {
    const items = [item('u', 'Upkeep', { is_upkeep: true }), item('c', 'Charlie'), item('a', 'Alpha'), item('b', 'Bravo')]
    const l = layoutItems(items, 3 * ITEM_W + 80)
    expect(l.edges).toEqual([])
    expect(l.boxes.every((b) => b.layer === null)).toBe(true)
    expect(l.boxes.map((b) => b.id)).toEqual(['a', 'b', 'c', 'u'])
    const [a, b, c, u] = l.boxes
    expect(b!.x).toBeGreaterThan(a!.x)
    expect(c!.x).toBeGreaterThan(b!.x)
    expect(c!.y).toBe(a!.y)
    expect(u!.y).toBeGreaterThan(c!.y)
    expect(u!.x).toBe(a!.x)
    expect(l.height).toBeGreaterThanOrEqual(u!.y + ITEM_H)
  })

  it('a phone-width pane gets one column', () => {
    const l = layoutItems([item('a', 'A'), item('b', 'B')], 340)
    expect(new Set(l.boxes.map((b) => b.x)).size).toBe(1)
  })

  it('puts a chain in layers left to right, blockers first', () => {
    const items = [item('c', 'C', { waitsOn: [['b', 1]] }), item('b', 'B', { waitsOn: [['a', 1]] }), item('a', 'A')]
    const l = layoutItems(items, 1200)
    expect(l.boxes.map((b) => [b.id, b.layer]).sort()).toEqual([['a', 0], ['b', 1], ['c', 2]])
    expect(box(l, 'b').x).toBeGreaterThan(box(l, 'a').x + ITEM_W)
    expect(box(l, 'c').x).toBeGreaterThan(box(l, 'b').x + ITEM_W)
    expect(l.gridTop).toBeNull()
  })

  it('an item that waits on two levels sits after the deepest one (longest path)', () => {
    const items = [item('a', 'A'), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C', { waitsOn: [['b', 1], ['a', 1]] })]
    const l = layoutItems(items, 1200)
    expect(box(l, 'c').layer).toBe(2)
  })

  it('green gates: several items converge on one, which sits after them all and is centred against them', () => {
    const items = [
      item('gates', 'Green gates', { waitsOn: [['up', 2], ['rt', 3], ['ag', 1], ['mesh', 1]] }),
      item('up', 'Upkeep', { is_upkeep: true }),
      item('rt', 'Routines'),
      item('ag', 'Agents'),
      item('mesh', 'Mesh'),
    ]
    const l = layoutItems(items, 1200)
    for (const id of ['up', 'rt', 'ag', 'mesh']) {
      expect(box(l, id).layer).toBe(0)
      expect(box(l, id).x).toBe(box(l, 'rt').x)
    }
    expect(box(l, 'gates').layer).toBe(1)
    expect(l.edges.map((e) => [e.from, e.to, e.count]).sort()).toEqual([['ag', 'gates', 1], ['mesh', 'gates', 1], ['rt', 'gates', 3], ['up', 'gates', 2]])
    const ys = ['up', 'rt', 'ag', 'mesh'].map((id) => box(l, id).y)
    expect(box(l, 'gates').y).toBeCloseTo((Math.min(...ys) + Math.max(...ys)) / 2, 5)
    // the thick one is the one with the most links
    const w = (from: string) => l.edges.find((e) => e.from === from)!.width
    expect(w('rt')).toBeGreaterThan(w('up'))
    expect(w('up')).toBeGreaterThan(w('ag'))
    expect(l.edges.every((e) => !e.back && /^M[\d. -]+C/.test(e.path))).toBe(true)
  })

  it('arrows into one item enter at different heights along its left side, so converging arrows stay apart', () => {
    const items = [
      item('gates', 'Gates', { waitsOn: [['a', 1], ['b', 1], ['c', 1], ['d', 1]] }),
      item('a', 'A'), item('b', 'B'), item('c', 'C'), item('d', 'D'),
    ]
    const l = layoutItems(items, 1200)
    const g = box(l, 'gates')
    const ys = ['a', 'b', 'c', 'd'].map((id) => end(edge(l, id, 'gates').path)[1])
    expect(new Set(ys).size).toBe(4)
    for (const y of ys) expect(y).toBeGreaterThan(g.y)
    for (const y of ys) expect(y).toBeLessThan(g.y + ITEM_H)
    expect(end(edge(l, 'a', 'gates').path)[0]).toBe(g.x)
  })

  it('an arrow that skips a layer runs in a lane clear of the boxes it passes, not through them', () => {
    const items = [item('a', 'A'), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C', { waitsOn: [['b', 1], ['a', 1]] })]
    const l = layoutItems(items, 1200)
    const b = box(l, 'b')
    const long = edge(l, 'a', 'c')
    const lane = /L(-?[\d.]+) (-?[\d.]+)/.exec(long.path)
    expect(lane).not.toBeNull()
    const y = Number(lane![2])
    expect(y < b.y || y > b.y + ITEM_H).toBe(true)
    // and its label sits in the gap before the item it ends at, not over the box in the middle
    expect(long.label.x).toBeGreaterThan(b.x + ITEM_W)
    expect(long.label.x).toBeLessThan(box(l, 'c').x)
  })

  it('layers the items with edges and grids the rest below them', () => {
    const items = [item('b', 'B', { waitsOn: [['a', 1]] }), item('a', 'A'), item('x', 'Loose'), item('y', 'Lone')]
    const l = layoutItems(items, 1200)
    expect(box(l, 'x').layer).toBeNull()
    expect(l.gridTop).not.toBeNull()
    const layeredBottom = Math.max(box(l, 'a').y, box(l, 'b').y) + ITEM_H
    expect(l.gridTop!).toBeGreaterThanOrEqual(layeredBottom)
    expect(box(l, 'x').y).toBeGreaterThan(l.gridTop!)
    expect(box(l, 'y').y).toBeGreaterThan(l.gridTop!)
  })

  it('a cycle terminates, every item lands in a layer, one arrow is drawn backwards, and the result does not depend on input order', () => {
    const mk = () => [item('a', 'A', { waitsOn: [['c', 1]] }), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C', { waitsOn: [['b', 1]] })]
    const l = layoutItems(mk(), 1200)
    expect(l.boxes).toHaveLength(3)
    expect(l.boxes.every((b) => b.layer !== null)).toBe(true)
    expect(new Set(l.boxes.map((b) => b.layer)).size).toBe(3)
    expect(l.edges.filter((e) => e.back)).toHaveLength(1)
    expect(l.edges).toHaveLength(3)
    const flipped = layoutItems(mk().reverse(), 1200)
    expect(flipped).toEqual(l)
  })

  it('two items that wait on each other, and a self-contained pair of cycles, still lay out', () => {
    const l = layoutItems([item('a', 'A', { waitsOn: [['b', 1]] }), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C', { waitsOn: [['d', 1]] }), item('d', 'D', { waitsOn: [['c', 1]] })], 1200)
    expect(l.boxes.map((b) => b.layer)).toEqual(expect.arrayContaining([0, 1]))
    expect(l.edges).toHaveLength(4)
  })

  it('no items is an empty drawing', () => {
    expect(layoutItems([], 800)).toMatchObject({ boxes: [], edges: [], gridTop: null })
  })
})

import '../../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import { counts, item } from './item.fixtures'
import { ItemGraph } from './ItemGraph'

let unmount = async () => {}
const unmounts: (() => Promise<void>)[] = []
async function mount(items: Item[], onOpen: (id: string) => void = () => {}) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(ItemGraph, { items, onOpen })))
  unmount = () => act(async () => root.unmount())
  unmounts.push(unmount)
  return host
}
afterEach(async () => {
  for (const u of unmounts.splice(0)) await u()
  document.body.replaceChildren()
})

const boxes = (host: HTMLElement) => [...host.querySelectorAll<HTMLButtonElement>('button[data-item]')]
const box = (host: HTMLElement, id: string) => host.querySelector<HTMLButtonElement>(`button[data-item="${id}"]`)!
const waiting = (task: string) => ({ head: 'Ship it?', key: `review:${task}`, kind: 'review' as const, since_ms: 0, task, task_key: null, title: task })

const ALPHA = item('a', 'Tool profiles', {
  status: 'moving',
  counts: counts({ doing: 1, todo: 2, done: 3, blocked: 2 }),
  waiting_on_you: [waiting('t1'), waiting('t2')],
})

test('one real button per item with its name, status word, task count, waiting-on-you count and progress', async () => {
  const host = await mount([ALPHA, item('b', 'Voice & talk', { status: 'in_review', counts: counts({ review: 1, done: 1 }) })])
  expect(boxes(host).map((b) => b.dataset.item)).toEqual(['a', 'b'])
  const a = box(host, 'a')
  expect(a.tagName).toBe('BUTTON')
  expect(a.getAttribute('type')).toBe('button')
  expect(a.textContent).toContain('Tool profiles')
  expect(a.textContent).toContain('Moving')
  expect(a.textContent).toContain('8 tasks')
  expect(a.textContent).toContain('2 waiting on you')
  expect(a.textContent).toContain('3/8 done')
  expect(box(host, 'b').textContent).toContain('In review')
  expect(box(host, 'b').textContent).not.toContain('waiting on you')
  const fill = a.querySelector<HTMLElement>('[data-progress]')!
  expect(fill.style.width).toBe('37.5%')
})

test('the status shows in theme tokens on the pill and the progress fill; the card itself stays neutral', async () => {
  const host = await mount([ALPHA])
  const a = box(host, 'a')
  expect(a.style.borderColor).toBe('')
  expect(a.querySelector<HTMLElement>('[data-progress]')!.style.background).toBe('var(--status-success-fg)')
})

test('the status word is the engine\'s, never worked out from the counts', async () => {
  // every task done, but the engine says the item is Waiting (say, a decision is open): the box says Waiting
  const host = await mount([item('a', 'A', { status: 'waiting', counts: counts({ done: 4 }) })])
  expect(box(host, 'a').textContent).toContain('Waiting')
  expect(box(host, 'a').textContent).not.toContain('Done')
})

test('the accessible name carries status, counts and what the item is blocked on', async () => {
  const host = await mount([item('g', 'Green gates'), item('r', 'Routines', { waitsOn: [['g', 3]] }), item('x', 'Voice', { waitsOn: [['g', 1], ['r', 2]] })])
  expect(box(host, 'r').getAttribute('aria-label')).toContain('blocked on 3 tasks in Green gates')
  const x = box(host, 'x').getAttribute('aria-label')!
  expect(x).toContain('blocked on 1 task in Green gates')
  expect(x).toContain('2 tasks in Routines')
  expect(box(host, 'g').getAttribute('aria-label')).not.toContain('blocked on')
})

test('draws an arrow per dependency, labelled with its count and thicker the more links it stands for', async () => {
  const host = await mount([item('g', 'Gates'), item('r', 'Routines', { waitsOn: [['g', 3]] }), item('x', 'Voice', { waitsOn: [['g', 1]] })])
  const paths = [...host.querySelectorAll<SVGPathElement>('path[data-edge]')]
  expect(paths.map((p) => p.dataset.edge).sort()).toEqual(['g>r', 'g>x'])
  const w = (id: string) => Number(host.querySelector(`path[data-edge="${id}"]`)!.getAttribute('stroke-width'))
  expect(w('g>r')).toBeGreaterThan(w('g>x'))
  expect([...host.querySelectorAll('text[data-edge-label]')].map((t) => [t.getAttribute('data-edge-label'), t.textContent]).sort()).toEqual([['g>r', '3'], ['g>x', '1']])
})

test('items with no dependencies draw no arrows and no layered heading; mixed ones grid the loose under a heading', async () => {
  const flat = await mount([item('a', 'A'), item('b', 'B')])
  expect(flat.querySelectorAll('path[data-edge]')).toHaveLength(0)
  expect(flat.textContent).not.toContain('Not linked to another item')
  const mixed = await mount([item('a', 'A'), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C')])
  expect(mixed.textContent).toContain('Not linked to another item')
  const left = (id: string) => parseFloat(box(mixed, id).style.left)
  expect(left('b')).toBeGreaterThan(left('a'))
})

test('a click opens the item', async () => {
  const onOpen = vi.fn()
  const host = await mount([item('a', 'A'), item('b', 'B')], onOpen)
  await act(async () => box(host, 'b').click())
  expect(onOpen).toHaveBeenCalledExactlyOnceWith('b')
})

test('a blocker cycle still draws every item and arrow', async () => {
  const host = await mount([item('a', 'A', { waitsOn: [['c', 1]] }), item('b', 'B', { waitsOn: [['a', 1]] }), item('c', 'C', { waitsOn: [['b', 1]] })])
  expect(boxes(host)).toHaveLength(3)
  expect(host.querySelectorAll('path[data-edge]')).toHaveLength(3)
})

test('no items says so', async () => {
  const host = await mount([])
  expect(host.textContent).toContain('No items yet')
  expect(boxes(host)).toHaveLength(0)
})

test('two mounted item graphs use different marker ids, each arrow pointing at its own graph\'s marker', async () => {
  const items = [item('g', 'Gates'), item('r', 'Routines', { waitsOn: [['g', 1]] })]
  const one = await mount(items)
  const two = await mount(items)
  const marker = (host: HTMLElement) => host.querySelector('marker')!.id
  const [a, b] = [marker(one), marker(two)]
  expect(a).not.toBe(b)
  for (const [host, id] of [[one, a], [two, b]] as const) {
    expect(id).toMatch(/^[A-Za-z][\w-]*$/) // safe in url(#…) and as an id: no colons from useId
    expect(host.querySelector('path[data-edge]')!.getAttribute('marker-end')).toBe(`url(#${id})`)
  }
})

test('a 3-digit count fits its pill, and the pill stays centred on the arrow label', async () => {
  const host = await mount([item('g', 'Gates'), item('r', 'Routines', { waitsOn: [['g', 1234] ] }), item('x', 'Voice', { waitsOn: [['g', 7]] })])
  const pill = (edge: string) => host.querySelector(`text[data-edge-label="${edge}"]`)!.previousElementSibling as SVGRectElement
  const big = pill('g>r')
  const small = pill('g>x')
  expect(Number(big.getAttribute('width'))).toBeGreaterThanOrEqual(4 * 7.2 + 8) // four 12 px semibold digits and room either side
  expect(Number(big.getAttribute('width'))).toBeGreaterThan(Number(small.getAttribute('width')))
  const label = host.querySelector('text[data-edge-label="g>r"]')!
  expect(Number(big.getAttribute('x')) + Number(big.getAttribute('width')) / 2).toBeCloseTo(Number(label.getAttribute('x')))
})

test('draws item-to-item arrows from depends_on labelled with counts and distinguishes waiting vs blocked badges', async () => {
  const host = await mount([
    item('p', 'Tool profiles', {
      status: 'moving',
      cross_item_edges: [],
      depends_on: [],
      blocks: [{ item: 'tg', name: 'Task graphs', count: 6 }],
    }),
    item('tg', 'Task graphs', {
      status: 'waiting',
      cross_item_edges: [],
      depends_on: [{ item: 'p', name: 'Tool profiles', count: 6 }],
      blocks: [],
    }),
    item('blk', 'Blocked inside', {
      status: 'blocked',
      cross_item_edges: [],
      depends_on: [],
      blocks: [],
    }),
  ])
  const edge = host.querySelector<SVGPathElement>('path[data-edge="p>tg"]')
  expect(edge).not.toBeNull()
  expect(host.querySelector('text[data-edge-label="p>tg"]')?.textContent).toBe('6')
  const waitPill = box(host, 'tg').querySelector<HTMLElement>('[data-status="waiting"]')!
  const blkPill = box(host, 'blk').querySelector<HTMLElement>('[data-status="blocked"]')!
  expect(waitPill.textContent).toContain('Waiting')
  expect(blkPill.textContent).toContain('Blocked')
  expect(waitPill.style.borderColor).not.toBe(blkPill.style.borderColor)
})

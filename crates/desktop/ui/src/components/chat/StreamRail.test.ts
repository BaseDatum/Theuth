import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { DeskStream } from '@/lib/streams'
import type { Entry } from '@/store/sessions'
import { StreamHeaderPills } from './StreamHeaderPills'
import { StreamRail } from './StreamRail'

let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  host = null
  root = null
})

function render(node: ReturnType<typeof createElement>) {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => root!.render(node))
  return host
}

const makeStream = (id: string, label: string, live: boolean, forkSeq: number): DeskStream => ({
  id,
  label,
  color: label === 's1' ? 'var(--chart-1)' : 'var(--chart-2)',
  live,
  running: live,
  state: live ? 'running' : 'idle',
  forkSeq,
  model: 'claude-sonnet-4',
  title: label,
  archived: !live,
  startedAt: '2026-12-04T10:00:00Z',
  finishedAt: live ? null : '2026-12-04T10:04:00Z',
  task: { id: label === 's1' ? 'T-412' : 'T-398', title: 'cert expiry', state: 'doing' },
})

const entries: Entry[] = [
  { id: 'e1', kind: 'user', text: 'review deploy', turn: 179 },
  {
    id: 'e2',
    kind: 'assistant',
    text: 'checking manifests',
    open: false,
    context: { target: { kind: 'message', seq: 184 }, active: true, removed: false, remove_with: [], attachments: [] },
  },
  {
    id: 'e3',
    kind: 'stream_done',
    stream: 's2',
    text: 'T-398 → review, 9 turns, $0.06',
    summary: 'T-398 → review',
    turns: 9,
    cost: '$0.06',
    seq: 186,
  },
]

test('StreamRail renders null when 0 streams are live (zero-stream collapse invariant)', () => {
  const el = render(
    createElement(StreamRail, {
      deskId: 'desk-1',
      deskRunning: false,
      streams: [makeStream('st-2', 's2', false, 179)],
      entries,
      selectedId: null,
      onSelect: vi.fn(),
      height: 400,
    }),
  )
  expect(el.querySelector('[data-stream-rail]')).toBeNull()
  expect(el.innerHTML).toBe('')
})

test('StreamRail renders s0 trunk, live lane, done-join curve, has no background box, and fires onSelect', () => {
  const onSelect = vi.fn()
  const el = render(
    createElement(StreamRail, {
      deskId: 'desk-1',
      deskRunning: true,
      streams: [makeStream('st-1', 's1', true, 184), makeStream('st-2', 's2', false, 179)],
      entries,
      rowOffsets: new Map([
        ['e1', 58],
        ['e2', 148],
        ['e3', 320],
      ]),
      selectedId: 'st-1',
      onSelect,
      height: 500,
    }),
  )

  const rail = el.querySelector<HTMLElement>('[data-stream-rail]')!
  expect(rail).not.toBeNull()
  // Owner decision: no background tint, panel colour, or border box behind the rail.
  expect(rail.className).not.toMatch(/\bbg-/)
  expect(rail.className).not.toMatch(/\bborder/)

  const s0 = el.querySelector('[data-rail-lane="s0"]')!
  const s1 = el.querySelector('[data-rail-lane="s1"]')!
  const s2 = el.querySelector('[data-rail-lane="s2"]')!
  expect(s0).not.toBeNull()
  expect(s1.getAttribute('data-rail-live')).toBe('true')
  expect(s2.getAttribute('data-rail-live')).toBe('false')
  expect(s2.getAttribute('data-rail-done')).toBe('true')

  // Clicking s1 selects st-1; clicking s0 closes drawer (`null`).
  act(() => s1.dispatchEvent(new MouseEvent('click', { bubbles: true })))
  expect(onSelect).toHaveBeenCalledWith('st-1')

  act(() => s0.dispatchEvent(new MouseEvent('click', { bubbles: true })))
  expect(onSelect).toHaveBeenCalledWith(null)
})

test('StreamHeaderPills hides at 0 live streams and renders full, compact bar, and chevron row modes', () => {
  const onSelect = vi.fn()
  const emptyEl = render(
    createElement(StreamHeaderPills, {
      mode: 'full',
      deskRunning: false,
      streams: [],
      selectedId: null,
      onSelect,
    }),
  )
  expect(emptyEl.innerHTML).toBe('')

  const s1 = makeStream('st-1', 's1', true, 184)
  act(() => root?.unmount())
  host?.remove()

  const fullEl = render(
    createElement(StreamHeaderPills, {
      mode: 'full',
      deskRunning: true,
      deskTaskLabel: 'deploy review',
      streams: [s1],
      selectedId: null,
      onSelect,
    }),
  )
  expect(fullEl.textContent).toContain('s0')
  expect(fullEl.textContent).toContain('deploy review')
  expect(fullEl.textContent).toContain('s1')
  expect(fullEl.textContent).toContain('T-412')
  const s1Btn = [...fullEl.querySelectorAll('button')].find((b) => b.textContent?.includes('s1'))!
  act(() => s1Btn.click())
  expect(onSelect).toHaveBeenCalledWith('st-1')

  act(() => root?.unmount())
  host?.remove()
  const barEl = render(
    createElement(StreamHeaderPills, {
      mode: 'bar',
      deskRunning: true,
      streams: [s1],
      selectedId: null,
      onSelect,
    }),
  )
  expect(barEl.querySelector('button[aria-label="1 live stream"]')?.textContent).toContain('1')

  act(() => root?.unmount())
  host?.remove()
  const rowEl = render(
    createElement(StreamHeaderPills, {
      mode: 'row',
      deskRunning: true,
      deskTaskLabel: 'deploy review',
      streams: [s1],
      selectedId: null,
      onSelect,
    }),
  )
  expect(rowEl.textContent).toContain('s0')
  expect(rowEl.textContent).toContain('s1')
})

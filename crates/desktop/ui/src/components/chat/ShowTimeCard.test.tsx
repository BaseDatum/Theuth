import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { setZones } from '@/lib/timezones'
import type { Entry } from '@/store/sessions'
import { ShowTimeCard } from './ShowTimeCard'

type Tool = Extract<Entry, { kind: 'tool' }>
const T = Date.parse('2026-12-05T18:09:01.000Z')
const tool = (over: Partial<Tool>): Tool => ({ id: 'e1', kind: 'tool', callId: 'c1', name: 'show_time', args: {}, pending: false, child: false, ...over })
const result = (output: string, isError = false) => ({ output, isError, files: [] })
const EXAMPLE = `show_time v1 | t1=2026-12-05T18:09:01.000Z | t2=2026-12-05T18:09:01.000Z | t3=2026-12-05T18:09:01.000Z
t1: 2026-12-05T18:09:01Z → 2026-12-05T18:09:01.000Z (rfc3339)
t2: 1764958141 → 2026-12-05T18:09:01.000Z (epoch_s)
t3: 05/Dec/2026:18:09:01 +0000 → 2026-12-05T18:09:01.000Z (clf)`

let unmount = () => {}
async function mount(t: Tool) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(ShowTimeCard, { tool: t })))
  unmount = () => {
    act(() => root.unmount())
    host.remove()
  }
}
const cards = () => [...document.querySelectorAll('[data-show-time-card]')]
const rows = () => [...document.querySelectorAll<HTMLElement>('[data-time-row]')]
const strips = () => [...document.querySelectorAll<HTMLElement>('[data-time-delta]')].map((e) => e.textContent)

beforeEach(() => {
  localStorage.clear()
  setZones(['UTC', 'Europe/Paris'])
  vi.spyOn(Date, 'now').mockReturnValue(T + 14 * 60_000)
})
afterEach(() => {
  unmount()
  unmount = () => {}
  vi.restoreAllMocks()
  vi.useRealTimers()
})

test('the three-input receipt is one card: three labelled rows, each in UTC and a preferred zone, +0 s strips between', async () => {
  await mount(tool({ result: result(EXAMPLE) }))
  expect(cards()).toHaveLength(1)
  expect(rows().map((r) => r.dataset.timeRow)).toEqual(['t1', 't2', 't3'])
  for (const r of rows()) {
    expect(r.textContent).toContain('UTC')
    expect(r.textContent).toContain('Sat 5 Dec, 18:09:01')
    expect(r.textContent).toContain('Europe/Paris')
    expect(r.textContent).toContain('Sat 5 Dec, 19:09:01')
    expect(r.textContent).toContain('Local')
    expect(r.textContent).toContain('14 min ago')
  }
  expect(rows().map((r) => r.textContent)).toEqual([expect.stringContaining('rfc3339'), expect.stringContaining('epoch_s'), expect.stringContaining('clf')])
  expect(strips()).toEqual(['t2: +0 s after t1', 't3: +0 s after t2'])
})

test('a negative gap reads before; a single instant has no strip; an assumed note and an error row show', async () => {
  await mount(
    tool({
      result: result(`show_time v1 | a=2026-12-05T16:02:14.200Z | b=2026-12-05T16:02:11.000Z | c=ERR
a: 1764950534200 → 2026-12-05T16:02:14.200Z (epoch_ms)
b: Dec  5 16:02:11 → 2026-12-05T16:02:11.000Z (syslog; assumed year 2026, zone UTC)
c: last tuesday-ish → error: could not parse`),
    }),
  )
  expect(strips()).toEqual(['b: -3.2 s before a'])
  const [a, b, c] = rows()
  expect(a!.textContent).toContain('16:02:14.200')
  expect(b!.textContent).toContain('assumed year 2026, zone UTC')
  expect(c!.textContent).toContain('last tuesday-ish')
  expect(c!.textContent).toContain('could not parse')
  expect(c!.querySelector('.text-danger')).not.toBeNull()
  unmount()
  await mount(tool({ result: result('show_time v1 | t1=2026-12-05T18:09:01.000Z\nt1: 1764958141 → 2026-12-05T18:09:01.000Z (epoch_s)') }))
  expect(strips()).toEqual([])
})

test('running, with no result yet, is a one-line parsing state naming the labels from the args', async () => {
  await mount(tool({ pending: true, args: { times: ['1764958141', { value: 'x', label: 'deploy' }], reference: '2026-12-05T18:00:00Z' } }))
  expect(cards()).toHaveLength(1)
  expect(cards()[0]!.textContent).toContain('parsing times…')
  expect(cards()[0]!.textContent).toContain('t1')
  expect(cards()[0]!.textContent).toContain('deploy')
  expect(rows()).toHaveLength(0)
})

test('a running call with unusable args still renders', async () => {
  await mount(tool({ pending: true, args: undefined }))
  expect(cards()[0]!.textContent).toContain('parsing times…')
  unmount()
  await mount(tool({ pending: true, args: { times: 'nope' } }))
  expect(cards()[0]!.textContent).toContain('parsing times…')
})

test('a result that is not a v1 receipt falls back to its plain text', async () => {
  await mount(tool({ result: result('show_time: something odd', true) }))
  expect(rows()).toHaveLength(0)
  expect(document.body.textContent).toContain('show_time: something odd')
})

test('changing the preferred zones re-renders the mounted card in place', async () => {
  await mount(tool({ result: result(EXAMPLE) }))
  const card = cards()[0]!
  expect(card.textContent).not.toContain('Asia/Tokyo')
  await act(async () => setZones(['UTC', 'Europe/Paris', 'Asia/Tokyo']))
  expect(cards()[0]).toBe(card)
  expect(card.textContent).toContain('Asia/Tokyo')
  expect(card.textContent).toContain('Sun 6 Dec, 03:09:01')
})

test('one shared 30 s interval refreshes the relative time and is cleared on unmount', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
  await mount(tool({ result: result(EXAMPLE) }))
  const host2 = document.createElement('div')
  document.body.append(host2)
  const second = createRoot(host2)
  await act(async () => second.render(createElement(ShowTimeCard, { tool: tool({ callId: 'c2', result: result(EXAMPLE) }) })))
  expect(vi.getTimerCount()).toBe(1)
  expect(rows()[0]!.textContent).toContain('14 min ago')
  vi.mocked(Date.now).mockReturnValue(T + 16 * 60_000)
  await act(async () => vi.advanceTimersByTime(30_000))
  expect(rows()[0]!.textContent).toContain('16 min ago')
  await act(async () => second.unmount())
  host2.remove()
  expect(vi.getTimerCount()).toBe(1)
  unmount()
  unmount = () => {}
  expect(vi.getTimerCount()).toBe(0)
})

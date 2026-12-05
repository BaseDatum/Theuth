import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { BoardSearch } from './boardMemory'
import { FilterChips, FilterRow, chipsOf } from './FilterChips'
import { FilterMenu, SearchBox } from './FilterMenu'

let unmount = async () => {}
async function mount(node: ReturnType<typeof createElement>) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(node))
  unmount = () => act(async () => root.unmount())
  return host
}
afterEach(async () => {
  vi.useRealTimers()
  await unmount()
  document.body.replaceChildren()
})

const SEARCH: BoardSearch = { hide: ['blocked', 'done'], unblocked: true, prio: ['urgent', 'high'], q: 'deploy' }
const chips = (host: HTMLElement) => [...host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove filter"]')]

test('chipsOf words each active filter once', () => {
  expect(chipsOf(SEARCH).map((c) => c.label)).toEqual(['hide blocked', 'hide done', 'no open blockers', 'priority high+', 'title “deploy”'])
  expect(chipsOf({ prio: ['urgent', 'low'], needsYou: true }).map((c) => c.label)).toEqual(['needs you', 'priority urgent, low'])
  expect(chipsOf({})).toEqual([])
})

test('an active search shows a labelled chip per filter and the "N of M" count', async () => {
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 11, total: 24, onChange: () => {} }))
  expect(chips(host).map((b) => b.getAttribute('aria-label'))).toEqual([
    'Remove filter: hide blocked', 'Remove filter: hide done', 'Remove filter: no open blockers', 'Remove filter: priority high+', 'Remove filter: title “deploy”',
  ])
  expect(host.querySelector('[role="status"]')?.textContent).toBe('11 of 24 tasks')
  expect(host.textContent).toContain('Clear all')
})

test('clicking a chip clears just that filter; the last hidden state drops the key', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 1, total: 2, onChange }))
  await act(async () => chips(host)[0]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ hide: ['done'] })
  await act(async () => chips(host)[2]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ unblocked: undefined })
  await act(async () => chips(host)[4]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ q: undefined })
  await unmount()
  const only = await mount(createElement(FilterChips, { search: { hide: ['done'] }, shown: 1, total: 2, onChange }))
  await act(async () => chips(only)[0]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ hide: undefined })
})

test('Clear all clears every 242 filter and keeps nothing else to clear', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 1, total: 2, onChange }))
  const clear = [...host.querySelectorAll('button')].find((b) => b.textContent === 'Clear all')
  await act(async () => clear?.click())
  expect(onChange).toHaveBeenCalledWith({ hide: undefined, unblocked: undefined, q: undefined, prio: undefined, needsYou: undefined })
  await unmount()
  const none = await mount(createElement(FilterChips, { search: { project: 'sre' }, shown: 3, total: 3, onChange }))
  expect([...none.querySelectorAll('button')].some((b) => b.textContent === 'Clear all')).toBe(false)
  expect(chips(none)).toEqual([])
})

test('the preset the search equals is pressed; a click applies it, a second click removes it', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: { hide: ['blocked'], unblocked: true }, shown: 5, total: 9, onChange }))
  const preset = (label: string) => [...host.querySelectorAll('button[aria-pressed]')].find((b) => b.textContent === label) as HTMLButtonElement
  expect(preset('Not blocked').getAttribute('aria-pressed')).toBe('true')
  expect(preset('Active').getAttribute('aria-pressed')).toBe('false')
  await act(async () => preset('Active').click())
  expect(onChange).toHaveBeenLastCalledWith({ hide: ['backlog', 'blocked', 'done', 'cancelled'], unblocked: undefined, prio: undefined, needsYou: undefined })
  await act(async () => preset('Not blocked').click())
  expect(onChange).toHaveBeenLastCalledWith({ hide: undefined, unblocked: undefined, prio: undefined, needsYou: undefined })
})

test('the title search writes q once, 200 ms after the last key, trimmed; empty clears it', async () => {
  vi.useFakeTimers()
  const onCommit = vi.fn()
  const host = await mount(createElement(SearchBox, { value: undefined, onCommit }))
  const input = host.querySelector('input') as HTMLInputElement
  const type = async (v: string) => {
    const set = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), 'value')?.set
    set?.call(input, v)
    await act(async () => void input.dispatchEvent(new Event('input', { bubbles: true })))
  }
  await type('dep')
  await type(' deploy ')
  await act(async () => void vi.advanceTimersByTime(199))
  expect(onCommit).not.toHaveBeenCalled()
  await act(async () => void vi.advanceTimersByTime(1))
  expect(onCommit).toHaveBeenCalledTimes(1)
  expect(onCommit).toHaveBeenLastCalledWith('deploy')
  await type('')
  await act(async () => void vi.advanceTimersByTime(200))
  expect(onCommit).toHaveBeenLastCalledWith(undefined)
})

// 882: on a phone the chips are the page's own single scrolling row, with Clear first (the mascot button floats bottom-right).
const mountRow = (search: BoardSearch, toggled: boolean | null = null, onChange: (p: Partial<BoardSearch>) => void = () => {}) =>
  mount(createElement(FilterRow, { phone: true, toggled, search, shown: 3, total: 9, onChange }))

test('phone: with filters on the page row shows every chip, the count and Clear as its FIRST item', async () => {
  const onChange = vi.fn()
  const host = await mountRow(SEARCH, null, onChange)
  const bar = host.querySelector('[data-slot="filter-chips"]') as HTMLElement
  expect(bar).not.toBeNull()
  expect(bar.dataset.phone).toBe('true')
  expect(bar.className).toContain('flex-nowrap')
  expect(bar.className).toContain('overflow-x-auto')
  expect(chips(host)).toHaveLength(5)
  const first = bar.querySelector('button') as HTMLButtonElement
  expect(first.textContent).toBe('Clear (5)')
  // order: Clear, then every active chip, then the count; the presets live in the sheet, not in this row
  const order = [...bar.querySelectorAll('button')].map((b) => b.getAttribute('aria-label') ?? b.textContent)
  expect(order[0]).toBe('Clear all 5 filters')
  expect(order.slice(1)).toEqual(chipsOf(SEARCH).map((c) => `Remove filter: ${c.label}`))
  expect(bar.querySelector('button[aria-pressed]')).toBeNull()
  expect(bar.textContent).not.toContain('Show:')
  expect([...bar.querySelectorAll('button')].filter((b) => b.textContent === 'Clear (5)')).toHaveLength(1)
  expect(host.querySelector('[role="status"]')?.textContent).toBe('3 of 9 tasks')
  for (const b of bar.querySelectorAll('button')) expect(b.className).toContain('h-11')
  await act(async () => first.click())
  expect(onChange).toHaveBeenCalledWith({ hide: undefined, unblocked: undefined, q: undefined, prio: undefined, needsYou: undefined })
  await act(async () => chips(host)[2]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ unblocked: undefined })
})

test('phone: no filter on, no row; the chevron choice overrides either way', async () => {
  expect((await mountRow({ project: 'sre' })).querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  expect((await mountRow(SEARCH, false)).querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  const open = await mountRow({}, true)
  expect(open.querySelector('[data-slot="filter-chips"]')).not.toBeNull()
  expect([...open.querySelectorAll('button')].some((b) => b.textContent?.startsWith('Clear'))).toBe(false)
  await unmount()
  const desktop = await mount(createElement(FilterRow, { phone: false, toggled: false, search: {}, shown: 1, total: 1, onChange: () => {} }))
  expect(desktop.querySelector('[data-slot="filter-chips"]')).not.toBeNull()
})

test('phone: the Filters button carries a chevron that toggles the row; the sheet does not repeat the chips', async () => {
  const onOpen = vi.fn()
  const host = await mount(createElement(FilterMenu, { search: SEARCH, phone: true, onChange: () => {}, chipsOpen: true, onChipsOpenChange: onOpen }))
  const chevron = host.querySelector('button[aria-label="Hide filter chips"]') as HTMLButtonElement
  expect(chevron.getAttribute('aria-expanded')).toBe('true')
  expect(chevron.className).toContain('h-11')
  await act(async () => chevron.click())
  expect(onOpen).toHaveBeenLastCalledWith(false)
  expect(host.querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  const desk = await mount(createElement(FilterMenu, { search: SEARCH, phone: false, onChange: () => {}, chipsOpen: true, onChipsOpenChange: onOpen }))
  expect(desk.querySelector('button[aria-label^="Hide filter chips"]')).toBeNull()
})

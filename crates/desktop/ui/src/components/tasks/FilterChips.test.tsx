import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { BoardSearch } from './boardMemory'
import { FilterChips, chipsOf } from './FilterChips'
import { SearchBox } from './FilterMenu'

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

import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { BoardSearch } from './boardMemory'
import { FilterChips, FilterRow, chipsOf } from './FilterChips'
import { type Choice, FilterMenu, SearchBox, ShowOnly, ownerChoices, projectChoices } from './FilterMenu'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { Task } from '@/rpc/bindings/method.roster.output'

let unmount = async () => {}
async function mount(node: ReturnType<typeof createElement>) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(node))
  unmount = () => act(async () => root.unmount())
  return host
}
const realMatchMedia = window.matchMedia
afterEach(async () => {
  window.matchMedia = realMatchMedia
  vi.useRealTimers()
  await unmount()
  document.body.replaceChildren()
})

const SEARCH: BoardSearch = { states: ['review', 'blocked'], owners: ['agent:backend-a'], projects: ['x', 'y'], unblocked: true, prio: ['urgent', 'high'], q: 'deploy' }
const chips = (host: HTMLElement) => [...host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove filter"]')]

test('chipsOf words each active filter once', () => {
  expect(chipsOf(SEARCH).map((c) => c.label)).toEqual(['state: review, blocked', 'owner: agent:backend-a', 'project: x, y', 'no open blockers', 'priority high+', 'title “deploy”'])
  expect(chipsOf({ owners: ['user', 'agent:qa'] }).map((c) => c.label)).toEqual(['owner: you, agent:qa'])
  expect(chipsOf({ prio: ['urgent', 'low'], needsYou: true }).map((c) => c.label)).toEqual(['needs you', 'priority urgent, low'])
  expect(chipsOf({})).toEqual([])
})

test('an active search shows a labelled chip per filter and the "N of M" count', async () => {
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 11, total: 24, onChange: () => {} }))
  expect(chips(host).map((b) => b.getAttribute('aria-label'))).toEqual([
    'Remove filter: state: review, blocked', 'Remove filter: owner: agent:backend-a', 'Remove filter: project: x, y', 'Remove filter: no open blockers', 'Remove filter: priority high+', 'Remove filter: title “deploy”',
  ])
  expect(host.querySelector('[role="status"]')?.textContent).toBe('11 of 24 tasks')
  expect(host.textContent).toContain('Clear all')
})

test('clicking a chip clears just that filter, the whole list at once', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 1, total: 2, onChange }))
  await act(async () => chips(host)[0]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ states: undefined })
  await act(async () => chips(host)[1]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ owners: undefined })
  await act(async () => chips(host)[2]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ projects: undefined })
  await act(async () => chips(host)[3]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ unblocked: undefined })
  await act(async () => chips(host)[5]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ q: undefined })
})

test('Clear all clears every 242 filter and keeps nothing else to clear', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: SEARCH, shown: 1, total: 2, onChange }))
  const clear = [...host.querySelectorAll('button')].find((b) => b.textContent === 'Clear all')
  await act(async () => clear?.click())
  expect(onChange).toHaveBeenCalledWith({ states: undefined, owners: undefined, projects: undefined, unblocked: undefined, q: undefined, prio: undefined, needsYou: undefined })
  await unmount()
  const none = await mount(createElement(FilterChips, { search: { project: 'sre' }, shown: 3, total: 3, onChange }))
  expect([...none.querySelectorAll('button')].some((b) => b.textContent === 'Clear all')).toBe(false)
  expect(chips(none)).toEqual([])
})

test('the preset the search equals is pressed; a click applies it, a second click removes it', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(FilterChips, { search: { states: ['backlog', 'todo', 'doing', 'review', 'done', 'cancelled'], unblocked: true }, shown: 5, total: 9, onChange }))
  const preset = (label: string) => [...host.querySelectorAll('button[aria-pressed]')].find((b) => b.textContent === label) as HTMLButtonElement
  expect(preset('Not blocked').getAttribute('aria-pressed')).toBe('true')
  expect(preset('Active').getAttribute('aria-pressed')).toBe('false')
  await act(async () => preset('Active').click())
  expect(onChange).toHaveBeenLastCalledWith({ states: ['todo', 'doing', 'review'], unblocked: undefined, prio: undefined, needsYou: undefined })
  await act(async () => preset('Not blocked').click())
  expect(onChange).toHaveBeenLastCalledWith({ states: undefined, unblocked: undefined, prio: undefined, needsYou: undefined })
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
  expect(chips(host)).toHaveLength(6)
  const first = bar.querySelector('button') as HTMLButtonElement
  expect(first.textContent).toBe('Clear (6)')
  // order: Clear, then every active chip, then the count; the presets live in the sheet, not in this row
  const order = [...bar.querySelectorAll('button')].map((b) => b.getAttribute('aria-label') ?? b.textContent)
  expect(order[0]).toBe('Clear all 6 filters')
  expect(order.slice(1)).toEqual(chipsOf(SEARCH).map((c) => `Remove filter: ${c.label}`))
  expect(bar.querySelector('button[aria-pressed]')).toBeNull()
  expect(bar.textContent).not.toContain('Show:')
  expect([...bar.querySelectorAll('button')].filter((b) => b.textContent === 'Clear (6)')).toHaveLength(1)
  expect(host.querySelector('[role="status"]')?.textContent).toBe('3 of 9 tasks')
  for (const b of bar.querySelectorAll('button')) expect(b.className).toContain('h-11')
  await act(async () => first.click())
  expect(onChange).toHaveBeenCalledWith({ states: undefined, owners: undefined, projects: undefined, unblocked: undefined, q: undefined, prio: undefined, needsYou: undefined })
  await act(async () => chips(host)[2]?.click())
  expect(onChange).toHaveBeenLastCalledWith({ projects: undefined })
})

test('phone: no filter on, no row, whatever the chevron says; with filters on the chevron choice decides', async () => {
  expect((await mountRow({ project: 'sre' })).querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  // owner bug: the chevron on an unfiltered board opened a row holding only "24 of 24 tasks" ("I see nothing")
  expect((await mountRow({}, true)).querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  expect((await mountRow(SEARCH, false)).querySelector('[data-slot="filter-chips"]')).toBeNull()
  await unmount()
  const open = await mountRow(SEARCH, true)
  expect(open.querySelector('[data-slot="filter-chips"]')).not.toBeNull()
  expect([...open.querySelectorAll('button')].some((b) => b.textContent?.startsWith('Clear'))).toBe(true)
  await unmount()
  const desktop = await mount(createElement(FilterRow, { phone: false, toggled: false, search: {}, shown: 1, total: 1, onChange: () => {} }))
  expect(desktop.querySelector('[data-slot="filter-chips"]')).not.toBeNull()
})

test('phone: the chevron beside Filters exists only while a filter is on (nothing to expand otherwise)', async () => {
  const none = await mount(createElement(FilterMenu, { search: {}, phone: true, onChange: () => {}, chipsOpen: false, onChipsOpenChange: () => {} }))
  expect(none.querySelector('button[aria-label$="filter chips"]')).toBeNull()
  expect(none.querySelector('button[aria-label="Filters"]')).not.toBeNull()
  await unmount()
  const some = await mount(createElement(FilterMenu, { search: { prio: ['urgent'] }, phone: true, onChange: () => {}, chipsOpen: false, onChipsOpenChange: () => {} }))
  expect(some.querySelector('button[aria-label="Show filter chips"]')).not.toBeNull()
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

// ---- the show-only lists --------------------------------------------------------------------------------------------

const OWNERS: Choice[] = [{ value: 'user', label: 'you' }, { value: 'agent:backend-a', label: 'agent:backend-a' }, { value: 'agent:qa', label: 'agent:qa' }]
const group = (host: HTMLElement, legend: string) => [...host.querySelectorAll('fieldset')].find((f) => f.querySelector('legend')?.textContent === legend) as HTMLFieldSetElement
const boxes = (g: HTMLElement) => [...g.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')]
const click = (el: HTMLElement | undefined) => act(async () => el?.click())

test('inline (the phone sheet): each list is a labelled group of labelled checkboxes; ticking writes the list in list order, All clears it', async () => {
  const onChange = vi.fn()
  const host = await mount(createElement(ShowOnly, { search: { states: ['blocked'] }, choices: { owners: OWNERS, projects: null }, onChange, inline: true }))
  const states = group(host, 'Show only these states')
  expect(boxes(states).map((b) => b.closest('label')?.textContent)).toEqual(['backlog', 'todo', 'doing', 'review', 'blocked', 'done', 'cancelled'])
  expect(boxes(states).filter((b) => b.checked).map((b) => b.closest('label')?.textContent)).toEqual(['blocked'])
  await click(boxes(states).find((b) => b.closest('label')?.textContent === 'review'))
  expect(onChange).toHaveBeenLastCalledWith({ states: ['review', 'blocked'] })
  await click(boxes(states).find((b) => b.closest('label')?.textContent === 'blocked'))
  expect(onChange).toHaveBeenLastCalledWith({ states: undefined })
  await click([...states.querySelectorAll('button')].find((b) => b.textContent === 'All'))
  expect(onChange).toHaveBeenLastCalledWith({ states: undefined })
  const owners = group(host, 'Show only these owners')
  expect(boxes(owners).map((b) => b.closest('label')?.textContent)).toEqual(['you', 'agent:backend-a', 'agent:qa'])
  await click(boxes(owners)[2])
  expect(onChange).toHaveBeenLastCalledWith({ owners: ['agent:qa'] })
  // no project list while the view is one project
  expect(group(host, 'Show only these projects')).toBeUndefined()
})

test('inline: the project list shows when the view spans projects; a selected value no longer offered stays untickable-away', async () => {
  const onChange = vi.fn()
  const host = await mount(
    createElement(ShowOnly, { search: { projects: ['gone'], owners: ['agent:old'] }, choices: { owners: OWNERS, projects: [{ value: 'x', label: 'x' }] }, onChange, inline: true }),
  )
  const projects = group(host, 'Show only these projects')
  expect(boxes(projects).map((b) => b.closest('label')?.textContent)).toEqual(['x', 'gone'])
  await click(boxes(projects)[1])
  expect(onChange).toHaveBeenLastCalledWith({ projects: undefined })
  expect(boxes(group(host, 'Show only these owners')).map((b) => b.closest('label')?.textContent)).toContain('agent:old')
})

test('desktop: each list is one trigger button reading "State" or "State: review, blocked"', async () => {
  const none = await mount(createElement(ShowOnly, { search: {}, choices: { owners: OWNERS, projects: [] }, onChange: () => {}, inline: false }))
  expect([...none.querySelectorAll('button')].map((b) => b.textContent)).toEqual(['State', 'Owner', 'Project'])
  await unmount()
  const some = await mount(createElement(ShowOnly, { search: { states: ['review', 'blocked'], owners: ['user'] }, choices: { owners: OWNERS, projects: null }, onChange: () => {}, inline: false }))
  expect([...some.querySelectorAll('button')].map((b) => b.textContent)).toEqual(['State: review, blocked', 'Owner: you'])
})

test('the phone sheet carries the lists (on a phone) but the desktop Filters popover does not repeat them', async () => {
  const choices = { owners: OWNERS, projects: null }
  const desk = await mount(createElement(FilterMenu, { search: {}, phone: false, choices, onChange: () => {}, chipsOpen: true, onChipsOpenChange: () => {} }))
  await click(desk.querySelector('button[aria-label^="Filters"]') as HTMLElement)
  expect(document.body.textContent).not.toContain('Show only these states')
  await unmount()
  document.body.replaceChildren()
  const phone = await mount(createElement(FilterMenu, { search: {}, phone: true, choices, onChange: () => {}, chipsOpen: true, onChipsOpenChange: () => {} }))
  await click(phone.querySelector('button[aria-label^="Filters"]') as HTMLElement)
  expect(document.body.textContent).toContain('Show only these states')
  expect(document.body.textContent).toContain('Show only these owners')
})

const t = (x: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 'x', title: 't', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'todo', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], ...x,
  })

test('owner and project choices: you first, the roster, then any other owner/project a task in view has', () => {
  const rows = [t({ owner: { type: 'agent', name: 'gone' }, project: 'z' }), t({ owner: { type: 'system' }, project: 'a' }), t({ owner: { type: 'agent', name: 'qa' }, project: null })]
  expect(ownerChoices(['qa', 'ops'], rows).map((c) => [c.value, c.label])).toEqual([
    ['user', 'you'], ['agent:qa', 'agent:qa'], ['agent:ops', 'agent:ops'], ['agent:gone', 'agent:gone'], ['system', 'system'],
  ])
  expect(projectChoices(['b'], rows).map((c) => c.value)).toEqual(['b', 'a', 'z'])
})

// ---- the phone sheet: every control the desktop popover and bar offer, reachable and touch height ----------------------

test('phone sheet: opening Filters shows search, presets, every show-only list, blockers and priority, none hidden, all 44 px rows', async () => {
  const choices = { owners: OWNERS, projects: [{ value: 'x', label: 'x' }] }
  // 390 px: the same media query `useIsMobile` reads, so the Filters button opens the bottom sheet, not the desktop popover
  window.matchMedia = ((query: string) => ({ matches: query.includes('max-width: 767px'), media: query, onchange: null, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, dispatchEvent: () => false })) as unknown as typeof window.matchMedia
  const host = await mount(createElement(FilterMenu, { search: {}, phone: true, choices, onChange: () => {}, chipsOpen: false, onChipsOpenChange: () => {} }))
  await click(host.querySelector('button[aria-label="Filters"]') as HTMLElement)
  const sheet = document.querySelector('[data-slot="sheet-content"]') as HTMLElement
  expect(sheet).not.toBeNull()
  const hiddenAbove = (el: Element) => {
    for (let e: Element | null = el; e; e = e.parentElement) {
      if (e.hasAttribute('hidden') || e.getAttribute('aria-hidden') === 'true' || /(^|\s)(hidden|h-0|max-h-0|invisible)(\s|$)/.test(e.getAttribute('class') ?? '')) return true
    }
    return false
  }
  const controls: Record<string, Element | null> = {
    search: sheet.querySelector('input[aria-label="Search task titles"]'),
    presets: sheet.querySelector('section[aria-label="Presets"]'),
    states: group(sheet, 'Show only these states'),
    owners: group(sheet, 'Show only these owners'),
    projects: group(sheet, 'Show only these projects'),
    blockers: [...sheet.querySelectorAll('label')].find((l) => l.textContent?.includes('Hide tasks waiting on open blockers')) ?? null,
    priority: sheet.querySelector('[aria-labelledby="filter-prio"]'),
  }
  for (const [name, el] of Object.entries(controls)) {
    expect(el, name).not.toBeNull()
    expect(hiddenAbove(el!), `${name} is not hidden`).toBe(false)
  }
  expect([...(controls.presets as Element).querySelectorAll('button')].map((b) => b.textContent)).toEqual(['Active', 'Not blocked', 'Needs you'])
  expect([...(controls.priority as Element).querySelectorAll('button')].map((b) => b.textContent)).toEqual(['urgent', 'high', 'medium', 'low'])
  // 44 px rows: every label row and button in the sheet's controls carries min-h-11 / h-11 (jsdom has no layout)
  const small = [...sheet.querySelectorAll('label, button:not([data-slot="sheet-close"]), input[type="search"]')].filter((e) => !/(^|\s)(min-h-11|h-11)(\s|$)/.test(e.getAttribute('class') ?? '')).map((e) => e.textContent || e.getAttribute('aria-label'))
  expect(small).toEqual([])
  // the lists do not scroll inside the sheet (the sheet does), so no row is behind a nested scroller
  for (const g of [controls.states, controls.owners, controls.projects]) expect((g as Element).querySelector('.overflow-y-auto')).toBeNull()
})

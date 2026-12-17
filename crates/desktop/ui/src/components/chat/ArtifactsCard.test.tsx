import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { FIXTURE_NOW, LINEAGE, makeArtifacts } from '@/dev/artifacts-data'
import { showArtifact } from '@/components/tiles/open'
import { useSessions } from '@/store/sessions'
import { ArtifactsCard } from './ArtifactsCard'

vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }))
vi.mock('@/components/tiles/open', () => ({ showArtifact: vi.fn() }))

const tick = () => new Promise<void>((r) => setTimeout(r, 0))
const run = (fn: () => unknown) => act(async () => { await fn(); await tick() })

let unmount = async () => {}
let offset: { mockRestore(): void }
let client: { mockRestore(): void }
async function mount(artifacts = makeArtifacts()) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await run(() => root.render(createElement(ArtifactsCard, { session: 's1', artifacts, settled: true, now: FIXTURE_NOW })))
  unmount = () => run(() => root.unmount())
}
const card = () => document.querySelector('[data-artifacts-card]')!
const items = () => [...card().querySelectorAll('li')]
const rowButtons = () => [...card().querySelectorAll<HTMLButtonElement>('li button')]
const filter = () => card().querySelector<HTMLInputElement>('input[aria-label="Filter artifacts"]')
const type = (input: HTMLInputElement, value: string) =>
  run(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })

beforeEach(() => {
  vi.clearAllMocks()
  // jsdom has no layout: the scroller measures as 288px, as it does in a browser.
  offset = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(288)
  // The virtualizer reads its viewport from `clientHeight`, rows from `offsetHeight`.
  client = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(288)
  Element.prototype.scrollIntoView = vi.fn()
  useSessions.setState({ sessions: {} })
  useSessions.getState().ensure('s1')
  useSessions.getState().setBackgroundExpanded('s1', 'artifacts', true)
})
afterEach(async () => {
  offset.mockRestore()
  client.mockRestore()
  await unmount()
  document.body.innerHTML = ''
})

test('2,000 artifacts mount a window of rows, not a list: fewer than 100 DOM rows, the 50-version name as one "v50" row', async () => {
  await mount()
  expect(items().length).toBeGreaterThan(5)
  expect(items().length).toBeLessThan(100)
  expect(card().querySelector('button[data-slot="collapsible-trigger"]')!.textContent).toBe('Artifacts1,301 names · 2,000 files')
  const lineage = rowButtons().filter((b) => b.title === LINEAGE)
  expect(lineage).toHaveLength(1)
  expect(lineage[0]!.textContent).toMatch(/^weekly-report v50 ?\d+[mhd]|^weekly-report.*v50/)
  expect([...lineage[0]!.querySelectorAll('span')].map((s) => s.textContent)).toContain('v50')
  // The next name has two versions: chip v2.
  expect([...rowButtons()[2]!.querySelectorAll('span')].map((s) => s.textContent)).toContain('v2')
})

test('a name with one version carries no version chip', async () => {
  await mount(makeArtifacts(30, FIXTURE_NOW))
  const rows = rowButtons().filter((b) => !b.hasAttribute('data-newest'))
  expect(rows.length).toBeGreaterThan(5)
  expect(rows.flatMap((b) => [...b.querySelectorAll('span')]).filter((s) => /^v\d+$/.test(s.textContent ?? ''))).toEqual([])
})

test('the Newest row opens the newest artifact in one tap; a row opens its name\'s newest version', async () => {
  await mount()
  const newest = card().querySelector<HTMLButtonElement>('[data-newest]')!
  expect(newest.textContent).toBe('Newest:weekly-reportv50· open')
  await run(() => newest.click())
  expect(showArtifact).toHaveBeenLastCalledWith('s1', 'c1999')
  const row = rowButtons().filter((b) => !b.hasAttribute('data-newest'))[1]!
  await run(() => row.click())
  const head = makeArtifacts().filter((a) => a.name === row.title).sort((x, y) => y.version - x.version)[0]!
  expect(head.version).toBe(2)
  expect(showArtifact).toHaveBeenLastCalledWith('s1', head.call_id)
})

test('day headers sit between the rows of their day, newest day first; rows are list items of a labelled list', async () => {
  await mount()
  expect(items()[0]!.textContent).toBe('Today')
  expect(items()[0]!.getAttribute('role')).toBe('presentation')
  const list = card().querySelector('ul')!
  expect(list.getAttribute('role')).toBe('list')
  expect(list.getAttribute('aria-label')).toBe('Artifacts')
  const first = items()[1]!
  expect(first.getAttribute('aria-posinset')).toBe('1')
  expect(first.getAttribute('aria-setsize')).toBe('1301')
  expect(first.querySelector('button')!.title).toBe(LINEAGE)
})

test('the filter input shows only above 8 names, and typing narrows the rows', async () => {
  await mount(makeArtifacts(8, FIXTURE_NOW))
  expect(rowButtons().filter((b) => !b.hasAttribute('data-newest'))).toHaveLength(8)
  expect(filter()).toBeNull()
  await unmount()
  document.body.innerHTML = ''

  await mount(makeArtifacts(9, FIXTURE_NOW))
  expect(filter()).not.toBeNull()
  expect(filter()!.type).toBe('search')
  await unmount()
  document.body.innerHTML = ''

  await mount()
  await type(filter()!, 'weekly')
  expect(rowButtons().filter((b) => !b.hasAttribute('data-newest')).map((b) => b.title)).toEqual([LINEAGE])
  // The counts are the session's, the Newest one-tap row steps aside while filtering.
  expect(card().querySelector('button[data-slot="collapsible-trigger"]')!.textContent).toBe('Artifacts1,301 names · 2,000 files')
  expect(card().querySelector('[data-newest]')).toBeNull()
  await type(filter()!, 'zzz')
  expect(rowButtons()).toHaveLength(0)
  expect(card().querySelector('[role="status"]')!.textContent).toBe('No artifact matches.')
  await type(filter()!, '')
  expect(card().querySelector('[data-newest]')).not.toBeNull()
  expect(items().length).toBeGreaterThan(5)
})

test('arrow keys move focus from row to row, skipping day headers', async () => {
  await mount()
  const rows = rowButtons().filter((b) => !b.hasAttribute('data-newest'))
  rows[0]!.focus()
  await run(() => rows[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true })))
  await act(async () => { await new Promise((r) => requestAnimationFrame(() => r(undefined))) })
  expect(document.activeElement).toBe(rows[1])
  await run(() => rows[1]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true })))
  await act(async () => { await new Promise((r) => requestAnimationFrame(() => r(undefined))) })
  expect(document.activeElement).toBe(rows[0])
})

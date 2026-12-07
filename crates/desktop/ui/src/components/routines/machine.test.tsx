import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Sessions from '@/store/sessions'

// Real `RoutineDetail` / `RoutinesView`; only the engine (`api`, the list/file/mesh queries) and routing are faked.
const env = vi.hoisted(() => ({
  list: [] as Record<string, unknown>[],
  file: undefined as Record<string, unknown> | undefined,
  entries: undefined as unknown[] | undefined,
  api: {} as Record<string, ReturnType<typeof vi.fn>>,
  unsupported: [] as string[],
  toast: vi.fn(),
  mesh: {
    self_id: 'eng-self',
    self_name: 'mac-1',
    peers: [{ id: 'eng-peer', name: 'build-A', reachable: true, last_seen_ms: 0 }],
    lease: { holder: null },
  },
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, className }: { to: string; params?: { name?: string; section?: string }; children: unknown; className?: string }) =>
    createElement('a', { href: to.replace('$name', params?.name ?? '').replace('$section', params?.section ?? ''), className }, children as never),
  useNavigate: () => () => {},
  useSearch: () => ({}),
  getRouteApi: () => ({ useSearch: () => ({}), useNavigate: () => () => {} }),
}))
vi.mock('@/rpc/capabilities', () => ({ useSupported: ({ methods }: { methods: string[] }) => !methods.some((m) => env.unsupported.includes(m)) }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('./RoutineChat', () => ({ RoutineChat: () => null }))
vi.mock('./graph/RoutineGraph', () => ({ default: () => null }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(env.toast, { error: env.toast, message: env.toast }) }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: env.mesh }), useAgents: () => ({ data: [] }), useBoardProjects: () => [] }))
vi.mock('@/components/autoresearch/queries', () => ({ KEY: ['autoresearch'], useAutoresearchApi: () => ({}), useStudies: () => ({ data: [] }) }))
vi.mock('@/components/dreaming/queries', () => ({ useDreamStatus: () => ({ data: undefined }) }))
vi.mock('@/components/agents/queries', () => ({ useModels: () => ({ data: [] }) }))
vi.mock('@/store/sessions', async (original) => ({
  ...(await original<typeof Sessions>()),
  useSessions: (sel: (s: unknown) => unknown) => sel({ sessions: { s1: { entries: env.entries } } }),
}))
vi.mock('./queries', () => ({
  KEY: ['schedules'],
  useRoutinesApi: () => env.api,
  useRoutines: () => ({ data: env.list, isPending: false, isError: false }),
  useRoutineFile: () => ({ data: env.file, isPending: env.file === undefined, isError: false }),
  useRoutineHistory: () => ({ data: [], isPending: false }),
  useSensors: () => ({ data: [] }),
  useNotHub: () => () => false,
}))

const { RoutineDetail } = await import('./RoutineDetail')
const { RoutinesView } = await import('./RoutinesView')
const { NEW, draftToFile } = await import('./draft')
const { hereLabel } = await import('./machine')

const row = (name: string, o: Record<string, unknown> = {}) => ({
  name, when: 'cron 0 9 * * *', describe: '', enabled: true, quiet: false, next: null, last: null, last_result: null, session: null, running: false, error: null,
  until: null, max_runs: null, runs: 0, approvals: true, cwd: null, agent: null, project: null, when_sensor: null, fire: null, mode: null, memory: null, expires: null,
  last_check: null, for: null, cooldown: null, timeout: null, model: null, run_timeout: null, created: null, sensor: null, engine: 'eng-self', unpinned: false, waiting: null, ...o,
})
const file = (name: string, o: Record<string, unknown> = {}) => ({ ...NEW, name, prompt: 'do it', engine: 'eng-self', ...o })

let host: HTMLElement
let root: ReturnType<typeof createRoot>
beforeEach(() => {
  env.list = []
  env.file = undefined
  env.entries = undefined
  env.unsupported = []
  env.toast.mockClear()
  env.api = { pin_schedule: vi.fn(async () => ({})), put_schedule: vi.fn(async (f: { name: string }) => row(f.name)) }
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
})

const mount = (node: React.ReactNode) => act(async () => root.render(createElement(QueryClientProvider, { client: new QueryClient() }, node)))
const button = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === text) as HTMLButtonElement | undefined
const detail = (name: string | null, chat?: string, section: 'overview' | 'prompt' = 'overview') => mount(createElement(RoutineDetail, { name, section, chat }))
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))
const engineSelect = () => host.querySelector('#rt-engine') as HTMLSelectElement
const runsOn = () => [...host.querySelectorAll('div')].find((d) => d.textContent === 'Runs on')?.nextElementSibling
const shown = (s: HTMLSelectElement) => s.selectedOptions[0]?.textContent
async function pick(select: HTMLSelectElement, value: string) {
  await act(async () => {
    select.value = value
    select.dispatchEvent(new Event('change', { bubbles: true }))
  })
}
async function type(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  await act(async () => {
    Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(el, value)
    el.dispatchEvent(new Event('input', { bubbles: true }))
  })
}
async function fillNew(name = 'daily') {
  await type(host.querySelector('#rt-name') as HTMLInputElement, name)
  await type(host.querySelector('#rt-prompt') as HTMLTextAreaElement, 'say hi')
}
const putArg = () => env.api.put_schedule!.mock.calls[0]![0] as { engine: string | null }
const draftEntries = (d: Record<string, unknown>) => [{ id: 'e1', kind: 'tool', callId: 'c1', name: 'routine_draft', args: { routines: [{ name: 'drafted', sentence: 's', cron: '0 9 * * *', prompt: 'p', ...d }] }, pending: false, child: false }]

// a) badge + one-press Run on this machine
test('a) an unpinned routine shows the No machine pinned badge in the list row and the detail; a pinned one does not', async () => {
  env.list = [row('lost', { unpinned: true, engine: null }), row('fine')]
  await mount(createElement(RoutinesView))
  const li = (n: string) => [...host.querySelectorAll('li')].find((x) => x.querySelector('a')?.getAttribute('href') === `/routines/${n}/overview`)!
  expect(li('lost').textContent).toContain('No machine pinned')
  expect(li('lost').querySelector('[title="This routine will not run until a machine is pinned"]')).not.toBeNull()
  expect(li('fine').textContent).not.toContain('No machine pinned')
  expect([...li('fine').querySelectorAll('button')].some((b) => b.textContent === 'Run on this machine')).toBe(false)

  env.file = file('lost', { engine: null })
  await detail('lost')
  expect(runsOn()?.querySelector('[title="This routine will not run until a machine is pinned"]')?.textContent).toBe('No machine pinned')
  env.list = [row('fine')]
  env.file = file('fine')
  await detail('fine')
  expect(runsOn()?.textContent).not.toContain('No machine pinned')
})

// pin_schedule is feature-detected: an engine without it still gets the Routines tab, only the pin actions go
test('a) without pin_schedule the list and the detail render, the badge stays and no pin button or Pin to… is in the DOM', async () => {
  env.unsupported = ['pin_schedule']
  env.list = [row('lost', { unpinned: true, engine: null })]
  await mount(createElement(RoutinesView))
  expect(host.textContent).toContain('lost')
  expect(host.textContent).toContain('No machine pinned')
  expect(button('Run on this machine')).toBeUndefined()
  env.file = file('lost', { engine: null })
  await detail('lost')
  expect(runsOn()?.textContent).toContain('No machine pinned')
  expect(button('Run on this machine')).toBeUndefined()
  expect(host.querySelector('select[aria-label="Pin to…"]')).toBeNull()
  expect(engineSelect()).not.toBeNull()
})

test('a) a routines requirements module does not list pin_schedule', async () => {
  const { requirements, panelRequirements } = await import('./requirements')
  expect([...requirements.methods, ...panelRequirements.methods]).not.toContain('pin_schedule')
})

test('a) Run on this machine (list row and detail) calls pin_schedule(name, null)', async () => {
  env.list = [row('lost', { unpinned: true, engine: null })]
  await mount(createElement(RoutinesView))
  await act(async () => button('Run on this machine')!.click())
  expect(env.api.pin_schedule).toHaveBeenCalledWith('lost', null)
  env.api.pin_schedule!.mockClear()
  env.file = file('lost', { engine: null })
  await detail('lost')
  await act(async () => button('Run on this machine')!.click())
  expect(env.api.pin_schedule).toHaveBeenCalledWith('lost', null)
})

test('a) Run on this machine is disabled while the pin is pending', async () => {
  env.api.pin_schedule!.mockReturnValue(new Promise(() => {}))
  env.list = [row('lost', { unpinned: true, engine: null })]
  await mount(createElement(RoutinesView))
  await act(async () => button('Run on this machine')!.click())
  await settle()
  expect(button('Run on this machine')!.disabled).toBe(true)
})

// b) Pin to…
test('b) Pin to… pins to the picked machine id; an RPC error shows its text', async () => {
  env.list = [row('lost', { unpinned: true, engine: null })]
  env.file = file('lost', { engine: null })
  await detail('lost')
  const sel = host.querySelector('select[aria-label="Pin to…"]') as HTMLSelectElement
  expect([...sel.options].map((o) => o.textContent)).toEqual(['Pin to…', 'mac-1 (this machine)', 'build-A'])
  await pick(sel, 'eng-peer')
  expect(env.api.pin_schedule).toHaveBeenCalledWith('lost', 'eng-peer')
  env.api.pin_schedule!.mockRejectedValue(new Error('engine: unknown engine `eng-gone` — pick one of: mac-1'))
  await pick(sel, 'eng-self')
  expect(env.toast).toHaveBeenCalledWith('engine: unknown engine `eng-gone` — pick one of: mac-1')
})

// c) new routine defaults
test('c) a new routine shows Runs on with this machine selected before any save, and sends no engine (the engine stamps itself)', async () => {
  await detail(null)
  expect(host.querySelector('label[for="rt-engine"]')?.textContent).toContain('Runs on')
  expect(shown(engineSelect())).toBe('mac-1 (this machine, default)')
  expect(engineSelect().value).toBe('eng-self')
  expect([...engineSelect().options].some((o) => o.value === '')).toBe(false)
  await fillNew()
  await act(async () => button('Create and start')!.click())
  expect(env.api.put_schedule).toHaveBeenCalledTimes(1)
  expect(putArg().engine ?? null).toBeNull()
  expect(shown(engineSelect())).toBe('mac-1 (this machine, default)')
})

test('c) picking this machine explicitly sends its id', async () => {
  await detail(null)
  await pick(engineSelect(), 'eng-peer')
  await pick(engineSelect(), 'eng-self')
  await fillNew()
  await act(async () => button('Create and start')!.click())
  expect(putArg().engine).toBe('eng-self')
})

test('c) a new routine whose name is already in the list is refused on the Name field and sends nothing', async () => {
  env.list = [row('daily', { engine: 'eng-peer' })]
  await detail(null)
  await fillNew('daily')
  await act(async () => button('Create and start')!.click())
  expect(env.api.put_schedule).not.toHaveBeenCalled()
  expect(host.querySelector('label[for="rt-name"]')?.parentElement?.textContent).toContain('already exists')
})

// d) pick another
test('d) picking another machine puts its id in put_schedule.engine', async () => {
  await detail(null)
  await pick(engineSelect(), 'eng-peer')
  await fillNew()
  await act(async () => button('Create and start')!.click())
  expect(putArg().engine).toBe('eng-peer')
})

// e) editing existing
test('e) editing a routine that has an engine keeps it; an unpinned one is not defaulted silently', async () => {
  env.list = [row('pinned', { engine: 'eng-peer' })]
  env.file = file('pinned', { engine: 'eng-peer' })
  await detail('pinned')
  expect(engineSelect().value).toBe('eng-peer')
  await detail('pinned', undefined, 'prompt')
  await type(host.querySelector('#rt-prompt') as HTMLTextAreaElement, 'changed')
  await act(async () => button('Save')!.click())
  expect(putArg().engine).toBe('eng-peer')

  env.api.put_schedule!.mockClear()
  env.list = [row('lost', { unpinned: true, engine: null })]
  env.file = file('lost', { engine: null })
  await detail('lost')
  expect(engineSelect().value).toBe('')
  expect(shown(engineSelect())).toBe('No machine pinned')
  await detail('lost', undefined, 'prompt')
  await type(host.querySelector('#rt-prompt') as HTMLTextAreaElement, 'changed')
  await act(async () => button('Save')!.click())
  expect(putArg().engine).toBeNull()
})

test('e) the saved routine shows its machine by name in the detail', async () => {
  env.list = [row('pinned', { engine: 'eng-peer' })]
  env.file = file('pinned', { engine: 'eng-peer' })
  await detail('pinned')
  const facts = [...host.querySelectorAll('div')].find((d) => d.textContent === 'Runs on')?.nextElementSibling
  expect(facts?.textContent).toBe('build-A')
})

// f) drafts
test('f) a routine draft carries its engine into the picker; no engine means this machine', async () => {
  env.entries = draftEntries({ engine: 'eng-peer' })
  await detail(null, 's1')
  expect(engineSelect().value).toBe('eng-peer')
  env.entries = draftEntries({})
  await mount(createElement('div'))
  await detail(null, 's1')
  expect(engineSelect().value).toBe('eng-self')
  expect(draftToFile({ name: 'x', sentence: '', prompt: 'p', engine: 'eng-peer' }).engine).toBe('eng-peer')
  expect(draftToFile({ name: 'x', sentence: '', prompt: 'p' }).engine).toBeNull()
})

test('f) a draft with an engine sends it in put_schedule; a draft without one sends none', async () => {
  env.entries = draftEntries({ engine: 'eng-peer' })
  await detail(null, 's1')
  await act(async () => button('Create and start')!.click())
  expect(putArg().engine).toBe('eng-peer')
  env.api.put_schedule!.mockClear()
  env.entries = draftEntries({ name: 'other' })
  await mount(createElement('div'))
  await detail(null, 's1')
  await act(async () => button('Create and start')!.click())
  expect(putArg().engine ?? null).toBeNull()
})

test('c) this machine reads (this Mac) only for the local engine on macOS, (this machine) otherwise', () => {
  expect([hereLabel(true, 'macos'), hereLabel(true, 'windows'), hereLabel(true, 'web'), hereLabel(false, 'macos')]).toEqual(['this Mac', 'this machine', 'this machine', 'this machine'])
})

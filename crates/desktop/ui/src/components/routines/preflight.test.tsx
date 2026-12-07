import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'

// Real `RoutineDetail` / `RoutinesView`; only the engine (`api`, the list/file queries) and routing are faked.
const env = vi.hoisted(() => ({ list: [] as Record<string, unknown>[], api: {} as Record<string, ReturnType<typeof vi.fn>>, toast: vi.fn() }))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children, className }: { to: string; params?: { name?: string; section?: string }; children: unknown; className?: string }) =>
    createElement('a', { href: to.replace('$name', params?.name ?? '').replace('$section', params?.section ?? ''), className }, children as never),
  useNavigate: () => () => {},
  useSearch: () => ({}),
  getRouteApi: () => ({ useSearch: () => ({}), useNavigate: () => () => {} }),
}))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(env.toast, { error: env.toast, message: env.toast }) }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: undefined }), useAgents: () => ({ data: [] }), useBoardProjects: () => [] }))
vi.mock('@/components/autoresearch/queries', () => ({ KEY: ['autoresearch'], useAutoresearchApi: () => ({}), useStudies: () => ({ data: [] }) }))
vi.mock('@/components/dreaming/queries', () => ({ useDreamStatus: () => ({ data: undefined }) }))
vi.mock('@/components/agents/queries', () => ({ useModels: () => ({ data: [] }) }))
vi.mock('./queries', () => ({
  KEY: ['schedules'],
  useRoutinesApi: () => env.api,
  useRoutines: () => ({ data: env.list, isPending: false, isError: false }),
  useRoutineFile: () => ({ data: undefined, isPending: true, isError: false }),
  useRoutineHistory: () => ({ data: [], isPending: false }),
  useSensors: () => ({ data: [] }),
  useNotHub: () => () => false,
}))

const { RoutineDetail } = await import('./RoutineDetail')
const { RoutinesView } = await import('./RoutinesView')
const { checksOf, testToastText } = await import('./preflight')

const row = (name: string, o: Record<string, unknown> = {}) => ({
  name, when: 'cron 0 9 * * *', describe: '', enabled: true, quiet: false, next: null, last: null, last_result: null, session: null, running: false, error: null,
  until: null, max_runs: null, runs: 0, approvals: true, cwd: null, agent: null, project: null, when_sensor: null, fire: null, mode: null, memory: null, expires: null,
  last_check: null, for: null, cooldown: null, timeout: null, model: null, run_timeout: null, created: null, sensor: null, engine: null, waiting: null, ...o,
})
const CHECKS = [
  { item: 'model', ok: true, reason: null },
  { item: 'effort', ok: true, reason: null },
  { item: 'cwd', ok: false, reason: 'no such directory: ~/gone' },
  { item: 'agent', ok: true, reason: null },
  { item: 'secrets', ok: false, reason: 'gh_token is not in the vault' },
]
const VERDICT = { sensor: 'pr_watch.py', elapsed_ms: 1200, fire: true, hash: 'a1b2c3d4e5f6', flaps: false, probe: null, would_fire: true, needs_approvals_off: false, error: null }

let host: HTMLElement
let root: ReturnType<typeof createRoot>
beforeEach(() => {
  env.api = { test_schedule: vi.fn() }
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
async function pressTest() {
  await act(async () => button('Test')!.click())
}
const detail = (name: string) => mount(createElement(RoutineDetail, { name, section: 'overview', chat: undefined }))

test('a plain cron routine: Test renders the pre-flight checklist with passed and failed rows and the reasons', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ checks: CHECKS })
  await detail('morning')
  await pressTest()
  expect(env.api.test_schedule).toHaveBeenCalledWith('morning')
  const list = host.querySelector('ul[aria-label="Pre-flight checks"]')!
  expect(list).not.toBeNull()
  expect(host.textContent).toContain('Pre-flight: 2 checks failed')
  const items = [...list.querySelectorAll('li')].map((li) => li.textContent)
  expect(items).toEqual(['passed:model', 'passed:effort', 'failed:cwdno such directory: ~/gone', 'passed:agent', 'failed:secretsgh_token is not in the vault'])
  expect(host.textContent).not.toContain('not a watcher')
})

test('all checks pass: the summary says so and no failure reason shows', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ checks: CHECKS.filter((c) => c.ok) })
  await detail('morning')
  await pressTest()
  expect(host.textContent).toContain('Pre-flight: all checks passed')
  expect(host.textContent).not.toContain('failed')
})

test('an older engine answers without checks: no checklist and no error', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({})
  await detail('morning')
  await pressTest()
  expect(host.querySelector('ul[aria-label="Pre-flight checks"]')).toBeNull()
  expect(env.toast).not.toHaveBeenCalled()
})

test('a watcher shows its verdict card and the checklist', async () => {
  env.list = [row('pr', { when: 'every 60s', when_sensor: 'pr_watch.py repo=a/b', sensor: 'pr_watch.py', fire: 'on_change', mode: 'skip', memory: 'continue' })]
  env.api.test_schedule!.mockResolvedValue({ ...VERDICT, checks: CHECKS })
  await detail('pr')
  await pressTest()
  expect(host.textContent).toContain('sensor pr_watch.py')
  expect(host.textContent).toContain('would fire now')
  expect(host.querySelectorAll('ul[aria-label="Pre-flight checks"] li')).toHaveLength(5)
})

const PLAIN = { sensor: '', elapsed_ms: 0, fire: false, hash: '', flaps: false, probe: null, would_fire: false, needs_approvals_off: false, error: null }
const NINE = ['model', 'effort', 'cwd', 'agent', 'engine', 'sensor', 'until', 'secrets', 'environments'].map((item) => ({ item, ok: true, reason: null as string | null }))
const SENSOR_NOISE = ['would not fire now', 'would fire now', 'payload stable', 'probe', 'sensor']

test('a plain verdict (sensor "", 9 checks, 1 failing): the heading and checklist, none of the sensor rows', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ ...PLAIN, checks: NINE.map((c) => (c.item === 'cwd' ? { ...c, ok: false, reason: 'no such directory: ~/gone' } : c)) })
  await detail('morning')
  await pressTest()
  expect(host.textContent).toContain('Pre-flight: 1 check failed')
  expect(host.querySelectorAll('ul[aria-label="Pre-flight checks"] li')).toHaveLength(9)
  // the checklist names an item `sensor`; the rest of the card must not carry any sensor wording
  const outside = host.textContent!.replace(/passed:sensor/g, '')
  for (const t of SENSOR_NOISE) expect(outside, t).not.toContain(t)
})

test('a plain verdict with every check passing: the all-passed heading', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ ...PLAIN, checks: NINE })
  await detail('morning')
  await pressTest()
  expect(host.textContent).toContain('Pre-flight: all checks passed')
  expect(host.textContent).not.toContain('would not fire now')
})

test('a watcher verdict keeps the sensor line, the fields and the checklist with the count summary', async () => {
  env.list = [row('pr', { when: 'every 60s', when_sensor: 'pr_watch.py repo=a/b', sensor: 'pr_watch.py' })]
  env.api.test_schedule!.mockResolvedValue({ ...VERDICT, sensor: 'github_pr', probe: 'ok: 3 open', checks: NINE })
  await detail('pr')
  await pressTest()
  expect(host.textContent).toContain('sensor github_pr')
  expect(host.textContent).toContain('would fire now')
  expect(host.textContent).toContain('probe: ok: 3 open')
  expect(host.textContent).toContain('All 9 checks passed')
  expect(host.textContent).not.toContain('Pre-flight: all checks passed')
})

test('an error verdict keeps the error card with the checklist', async () => {
  env.list = [row('pr', { when: 'every 60s', when_sensor: 'pr_watch.py repo=a/b', sensor: 'pr_watch.py' })]
  env.api.test_schedule!.mockResolvedValue({ ...VERDICT, error: 'exit 2: no token', checks: NINE })
  await detail('pr')
  await pressTest()
  expect(host.textContent).toContain('check broken: exit 2: no token')
  expect(host.querySelectorAll('ul[aria-label="Pre-flight checks"] li')).toHaveLength(9)
})

test('RoutinesView: the red Pre-flight failed badge shows only for lastPreflightOk === false', async () => {
  env.list = [row('bad', { last_preflight_ok: false }), row('good', { last_preflight_ok: true }), row('never', { last_preflight_ok: null }), row('old')]
  await mount(createElement(RoutinesView))
  const badges = [...host.querySelectorAll('li')].filter((li) => li.textContent?.includes('Pre-flight failed')).map((li) => li.querySelector('a')?.getAttribute('href'))
  expect(badges).toEqual(['/routines/bad/overview'])
  const camel = [row('camel', { lastPreflightOk: false })]
  env.list = camel
  await mount(createElement(RoutinesView))
  expect(host.textContent).toContain('Pre-flight failed')
})

const OLD_WATCHER = { sensor: 'pr_watch.py', elapsed_ms: 1200, fire: true, hash: 'a1b2c3d4e5f6', flaps: false, probe: null, would_fire: true, needs_approvals_off: false, error: null }
const watcherRow = () => row('pr', { when: 'every 60s', when_sensor: 'pr_watch.py repo=a/b', sensor: 'pr_watch.py' })
const lastToast = () => (env.toast.mock.calls.at(-1)?.[1] as { description: string }).description

test('checksOf / testToastText: a missing, null or non-array `checks` is "no checks", never a crash', () => {
  for (const v of [undefined, null, {}, { checks: null }, { checks: 'x' }]) expect(checksOf(v)).toBeNull()
  expect(checksOf({ checks: [{ item: 'cwd', ok: false }] })).toEqual([{ item: 'cwd', ok: false }])
  expect(testToastText(true, OLD_WATCHER, null)).toBe('sensor pr_watch.py · 1.2 s · fire: true · would fire now · hash a1b2c3d4…')
  expect(testToastText(true, OLD_WATCHER, [{ item: 'cwd', ok: true }])).toBe('sensor pr_watch.py · 1.2 s · fire: true · would fire now · hash a1b2c3d4… · All 1 check passed')
  expect(testToastText(false, undefined, null)).toBe('No pre-flight checks reported')
  expect(testToastText(false, {}, null)).toBe('No pre-flight checks reported')
  expect(testToastText(false, { sensor: '' }, [{ item: 'cwd', ok: false, reason: undefined }])).toBe('1 check failed')
})

test('a failed check without a reason (undefined or null) renders without crashing and without a reason span', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ checks: [{ item: 'cwd', ok: false }, { item: 'agent', ok: false, reason: null }] })
  await detail('morning')
  await pressTest()
  expect([...host.querySelectorAll('ul[aria-label="Pre-flight checks"] li')].map((li) => li.textContent)).toEqual(['failed:cwd', 'failed:agent'])
})

test('a watcher Test answered without `checks` (older engine) keeps the sensor verdict and shows no checklist', async () => {
  env.list = [watcherRow()]
  env.api.test_schedule!.mockResolvedValue(OLD_WATCHER)
  await detail('pr')
  await pressTest()
  expect(host.textContent).toContain('sensor pr_watch.py')
  expect(host.textContent).toContain('would fire now')
  expect(host.querySelector('ul[aria-label="Pre-flight checks"]')).toBeNull()
})

test('RoutinesView Test toast: a watcher without checks shows the sensor verdict', async () => {
  env.list = [watcherRow()]
  env.api.test_schedule!.mockResolvedValue(OLD_WATCHER)
  await mount(createElement(RoutinesView))
  await pressTest()
  expect(lastToast()).toBe('sensor pr_watch.py · 1.2 s · fire: true · would fire now · hash a1b2c3d4…')
})

test('RoutinesView Test toast: a cron routine with no checks and no sensor says so, never "undefined"', async () => {
  env.list = [row('morning')]
  for (const answer of [{}, { sensor: '', checks: null }]) {
    env.toast.mockClear()
    env.api.test_schedule!.mockResolvedValue(answer)
    await mount(createElement(RoutinesView))
    await pressTest()
    expect(lastToast()).toBe('No pre-flight checks reported')
    expect(lastToast()).not.toContain('undefined')
  }
})

test('RoutinesView Test toast: a cron routine with checks shows the count summary', async () => {
  env.list = [row('morning')]
  env.api.test_schedule!.mockResolvedValue({ sensor: '', checks: CHECKS })
  await mount(createElement(RoutinesView))
  await pressTest()
  expect(lastToast()).toBe('2 checks failed')
})

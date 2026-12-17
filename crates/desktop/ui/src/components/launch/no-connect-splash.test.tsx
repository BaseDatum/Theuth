// Regression tests for the iPhone/iPad "Connecting to <mesh name>" splash rule:
// - Cold launch of an already-paired app renders the last known route immediately and shows connection state only in
//   the status bar / phone status line — never StartupScreen.
// - Resume from background past the old 10 s grace period keeps the router mounted.
// - First-ever launch with no pairing, unpaired nodes, and refused engines still show StartupScreen.
// - Actions taken while connecting (send a message, start a session) queue in the outbox and complete once open.
import '@/components/settings/test-dom'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet } from '@tanstack/react-router'
import { act, createElement as h, useEffect, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { StartupScreen } from '@/components/launch/StartupScreen'
import { EngineSwitch } from '@/lib/engine-switch'
import { hasLastRoute, loadLastRoute, saveLastRoute } from '@/lib/last-route'
import { useOutbox } from '@/lib/outbox'
import { useApi } from '@/lib/rpc'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { canMountBeforeInfo, routerMounted, useConnection } from '@/store/connection'
import { EngineProvider, dropScope, scope } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useNotices } from '@/store/notices'

const env = vi.hoisted(() => ({ mobile: true, ios: true }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => env.mobile }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<typeof import('@/lib/platform')>()),
  isIos: () => env.ios,
  isDesktop: () => false,
  container: () => 'ios',
}))

const MESH: Engine = {
  id: 'mesh-home-1',
  name: 'studio-hub',
  meshName: 'Home Mesh',
  relayHost: 'relay.example',
  secure: true,
  pairedAt: 1_700_000_000_000,
  lastSeen: 1_700_000_001_000,
  order: 0,
  kind: 'mesh',
}

const UNPAIRED: Engine = {
  ...MESH,
  id: 'node-unpaired',
  name: 'offline-node',
  meshName: undefined,
  kind: 'engine',
  pairedAt: 0,
}

let root: Root | null = null
let host: HTMLDivElement

function makeTestRouter(initialEntry = '/') {
  const rootRoute = createRootRoute({
    component: () =>
      h(
        'div',
        { 'data-router-shell': 'true' },
        h(Outlet),
        h(PhoneStatusLine),
      ),
  })
  const indexRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/',
    component: () => h('div', { 'data-route': '/' }, 'New chat'),
  })
  const chatRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/c/$session',
    component: function ChatView() {
      const { session } = chatRoute.useParams()
      const api = useApi()
      const [status, setStatus] = useState('idle')
      return h(
        'div',
        { 'data-route': `/c/${session}` },
        h('h1', null, `Chat ${session}`),
        h(
          'button',
          {
            type: 'button',
            'data-send-btn': 'true',
            onClick: () => {
              setStatus('sending')
              void api.send_input(session, 'hello while connecting', [], null, 'cid-1').then(() => setStatus('sent'))
            },
          },
          'Send',
        ),
        h(
          'button',
          {
            type: 'button',
            'data-new-btn': 'true',
            onClick: () => {
              void api.new_session().then((id) => setStatus(`created:${id}`))
            },
          },
          'New',
        ),
        h('span', { 'data-send-status': 'true' }, status),
      )
    },
  })
  const routeTree = rootRoute.addChildren([indexRoute, chatRoute])
  return createRouter({ routeTree, history: createMemoryHistory({ initialEntries: [initialEntry] }) })
}

function TestShell({ engine, router }: { engine: string; router: ReturnType<typeof makeTestRouter> }) {
  const refused = useEngines((s) => s.presence[engine] === 'refused')
  const paired = useEngines((s) => canMountBeforeInfo(engine, s.engines, hasLastRoute(engine), env.ios))
  const ready = useConnection((s) =>
    routerMounted(s, refused, false, paired && (engine !== LOCAL || s.client !== null || !s.error)),
  )
  useEffect(() => {
    if (!ready) return
    const record = () => {
      const { pathname, href } = router.state.location
      saveLastRoute(engine, pathname, href)
    }
    record()
    return router.subscribe('onResolved', record)
  }, [engine, ready, router])

  return ready
    ? h(RouterProvider, { router } as never)
    : h(StartupScreen, { onRelaunch() {}, onQuit() {} })
}

async function mountShell(engine: string, router: ReturnType<typeof makeTestRouter>) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(
      <EngineProvider engine={engine}>
        <TestShell engine={engine} router={router} />
      </EngineProvider>,
    )
  })
}

beforeEach(() => {
  localStorage.clear()
  env.mobile = true
  env.ios = true
  useOutbox.setState({ held: [] })
  useNotices.getState().clear()
  useEventRate.getState().reset()
  useEngines.setState({ engines: [], active: LOCAL, presence: {}, link: {}, pairError: {}, nodes: {}, members: {}, hydrated: true })
  dropScope(LOCAL)
  dropScope(MESH.id)
  dropScope(UNPAIRED.id)
})

afterEach(() => {
  act(() => root?.unmount())
  root = null
  host?.remove()
  document.body.innerHTML = ''
  vi.useRealTimers()
})

test('cold launch of an already-paired mesh restores the last route and renders router + status line, NOT StartupScreen', async () => {
  saveLastRoute(MESH.id, '/c/sess-42', '/c/sess-42')
  useEngines.setState({ engines: [MESH], active: MESH.id, hydrated: true })

  const router = makeTestRouter('/')
  const sw = new EngineSwitch((href, opts) =>
    router.navigate({ href, replace: opts?.replace }).then(() => undefined),
  )
  await sw.activate(MESH.id, { pathname: '/', href: '/' }, loadLastRoute(MESH.id) ?? undefined)

  // Cold launch: info is still null, state is connecting, api is not wired yet.
  const conn = scope(MESH.id).connection
  expect(conn.getState().info).toBeNull()
  expect(conn.getState().state).toBe('connecting')

  await mountShell(MESH.id, router)

  expect(host.querySelector('[data-route="/c/sess-42"]')).not.toBeNull()
  expect(host.textContent).toContain('Chat sess-42')
  expect(host.querySelector('[data-phone-status]')!.textContent).toBe('connecting…')
  expect(host.textContent).not.toContain('Connecting to Home Mesh')

  // Transient socket drop while still cold-starting never brings back the splash.
  await act(async () => conn.setState({ state: 'reconnecting', error: 'link: socket closed' }))
  expect(host.querySelector('[data-route="/c/sess-42"]')).not.toBeNull()
  expect(host.textContent).not.toContain('Connecting to Home Mesh')
  expect(host.querySelector('[data-phone-status]')!.textContent).toContain('offline')
})

test('resume past the old 10 s grace period keeps the router mounted and never shows StartupScreen', async () => {
  vi.useFakeTimers()
  useEngines.setState({ engines: [MESH], active: MESH.id, hydrated: true })
  const conn = scope(MESH.id).connection
  conn.setState({ state: 'open', info: { name: 'Home Mesh' } as unknown as Info })

  const router = makeTestRouter('/c/sess-99')
  await mountShell(MESH.id, router)
  expect(host.textContent).toContain('Chat sess-99')

  await act(async () => conn.setState({ state: 'reconnecting', retryAt: Date.now() + 5_000, attempt: 1 }))
  await act(async () => void (await vi.advanceTimersByTimeAsync(15 * 60_000)))
  expect(host.querySelector('[data-route="/c/sess-99"]')).not.toBeNull()
  expect(host.textContent).not.toContain('Connecting to Home Mesh')
  expect(host.querySelector('[data-phone-status]')!.textContent).toContain('offline')

  await act(async () => conn.getState().setConnState('open'))
  expect(host.querySelector('[data-route="/c/sess-99"]')).not.toBeNull()
  expect(host.querySelector('[data-phone-status]')!.textContent).toContain('ev/s')
})

test('first-ever launch with no pairing, unpaired nodes, and refused engines still show StartupScreen', async () => {
  // 1. First-ever launch (no paired engines, no saved route, local engine starting): StartupScreen shows.
  const r1 = makeTestRouter('/')
  await mountShell(LOCAL, r1)
  expect(host.querySelector('[data-router-shell]')).toBeNull()
  expect(host.textContent).toContain('Starting theuth')
  act(() => root?.unmount())
  host.remove()

  // 2. Unpaired / offline-introduced node (pairedAt === 0): StartupScreen shows.
  useEngines.setState({ engines: [UNPAIRED], active: UNPAIRED.id, hydrated: true })
  const r2 = makeTestRouter('/')
  await mountShell(UNPAIRED.id, r2)
  expect(host.querySelector('[data-router-shell]')).toBeNull()
  expect(host.textContent).toContain('Connecting to offline-node')
  act(() => root?.unmount())
  host.remove()

  // 3. Refused paired mesh: StartupScreen shows so the user can re-pair or forget.
  useEngines.setState({ engines: [MESH], active: MESH.id, presence: { [MESH.id]: 'refused' }, hydrated: true })
  scope(MESH.id).connection.setState({ state: 'reconnecting', info: { name: 'Home Mesh' } as unknown as Info })
  const r3 = makeTestRouter('/c/sess-42')
  await mountShell(MESH.id, r3)
  expect(host.querySelector('[data-router-shell]')).toBeNull()
  expect(host.textContent).toContain('Connecting to Home Mesh')
  expect(host.textContent).toContain('Forget this node')
})

test('sending a message and starting a session while connecting on cold launch queue and complete once open', async () => {
  useEngines.setState({ engines: [MESH], active: MESH.id, hydrated: true })
  const conn = scope(MESH.id).connection
  const wireCalls: { method: string; params: unknown[] }[] = []
  const fakeClient = {
    call: vi.fn(async (method: string, params: unknown[]) => {
      wireCalls.push({ method, params })
      if (method === 'new_session') return 'sess-new'
      return 'sess-42'
    }),
  }

  // Mount while connecting and before `boot()` has even wired `client`/`api`.
  const router = makeTestRouter('/c/sess-42')
  await mountShell(MESH.id, router)

  await act(async () => host.querySelector<HTMLButtonElement>('[data-send-btn]')!.click())
  await act(async () => host.querySelector<HTMLButtonElement>('[data-new-btn]')!.click())

  // Both actions are held in the outbox; nothing reached the wire yet.
  expect(wireCalls).toEqual([])
  expect(useOutbox.getState().held.map((x) => x.text)).toEqual(['send_input', 'new_session'])
  expect(host.querySelector('[data-queued]')!.textContent).toContain('2 queued')

  // Client attaches and socket opens: queued actions flush in order automatically.
  await act(async () => {
    conn.setState({ client: fakeClient as unknown as RpcClient })
    conn.getState().setConnState('open')
  })

  await vi.waitFor(() => expect(wireCalls).toHaveLength(2))
  expect(wireCalls.map((c) => c.method)).toEqual(['send_input', 'new_session'])
  expect(wireCalls[0]!.params.slice(0, 2)).toEqual(['sess-42', 'hello while connecting'])
  expect(useOutbox.getState().held).toEqual([])
  expect(host.querySelector('[data-send-status]')!.textContent).toBe('created:sess-new')
})

import '@/lib/panes.testing'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const { notifyMock, place, standalone } = vi.hoisted(() => ({
  notifyMock: Object.assign(vi.fn(), { error: vi.fn() }),
  /** `true`: `openCreatedInPane` places nothing, as a lookup that matched an existing tile or a queue never flushed would. */
  place: { skip: false },
  standalone: { fail: false },
}))

vi.mock('@/lib/notify', () => ({ notify: notifyMock }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn(), routeWindow: (href: string) => ({ kind: 'page', path: href }) }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<object>()), isDesktop: () => true }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }))
vi.mock('@/components/chat/Panes', async (original) => {
  const real = await original<typeof import('@/components/chat/Panes')>()
  return { ...real, openCreatedInPane: (...a: Parameters<typeof real.openCreatedInPane>) => (place.skip ? null : real.openCreatedInPane(...a)) }
})
vi.mock('@/lib/panes', async (original) => {
  const real = await original<typeof import('@/lib/panes')>()
  return { ...real, openStandalonePayload: (...a: Parameters<typeof real.openStandalonePayload>) => (standalone.fail ? null : real.openStandalonePayload(...a)) }
})

import { LOCAL, useEngines } from '@/link/engines'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { tileId } from '@/lib/tiles'
import { resetTrace, setTrace } from '@/lib/trace'
import { terminalPath, useUserTerminals } from '@/store/terminals'
import { openInCli, TILE_READY_MS } from './OpenInCli'

function fakes() {
  const api = {
    engine_shell: vi.fn(async (_e?: string | null, shell?: string | null) => ({ engine: 'self-1', shell: shell ?? 'main' })),
    shell_input: vi.fn(async () => null),
  }
  const client = { stream: vi.fn(async (_m: string, _p: unknown[], _u: string, onItem: (c: unknown) => void) => (queueMicrotask(() => onItem({ type: 'reset', data: 'JCA=' })), async () => {})) }
  return { api, client }
}

describe('Open in CLI never fails silently', () => {
  beforeEach(() => {
    untile()
    localStorage.clear()
    useUserTerminals.getState().clear()
    notifyMock.error.mockReset()
    place.skip = false
    standalone.fail = false
    useEngines.setState({ active: LOCAL })
  })
  afterEach(() => untile())

  test('the tile was not laid out by the normal path: it is opened anyway, then the command is typed', async () => {
    tiling(['A'])
    place.skip = true
    const { api, client } = fakes()
    const term = await openInCli({ api, client: client as never, sessionId: 'B' })
    const leaf = tileLeaf(tileId('view', '', terminalPath(term!)))
    expect(usePanes.getState().leaves).toContain(leaf)
    expect(usePanes.getState().selected).toBe(leaf)
    expect(api.shell_input).toHaveBeenCalledWith(term!.shell, expect.stringContaining('--resume B\r'), null, 'self-1')
    expect(notifyMock.error).not.toHaveBeenCalled()
  })

  test('no way to lay the tile out: an error toast, nothing typed, no tile', async () => {
    tiling(['A'])
    place.skip = true
    standalone.fail = true
    const { api, client } = fakes()
    expect(await openInCli({ api, client: client as never, sessionId: 'B' })).toBeNull()
    expect(notifyMock.error).toHaveBeenCalledWith('Could not open the terminal tile.')
    expect(api.shell_input).not.toHaveBeenCalled()
    expect(usePanes.getState().leaves).toEqual(['A'])
  })

  test('with the interaction trace on, the entry, the early exit (with its reason) and the outcome are all recorded', async () => {
    setTrace(true, false)
    try {
      tiling(['A'])
      place.skip = true
      standalone.fail = true
      const failing = fakes()
      await openInCli({ api: failing.api, client: failing.client as never, sessionId: 'B' })
      standalone.fail = false
      const ok = fakes()
      await openInCli({ api: ok.api, client: ok.client as never, sessionId: 'B' })
      const log = (window as unknown as { __theuthTrace: Array<Record<string, unknown>> }).__theuthTrace.filter((r) => String(r.k).startsWith('cli.'))
      expect(log.map((r) => [r.k, r.reason ?? r.outcome ?? null])).toEqual([
        ['cli.enter', null],
        ['cli.shell', null],
        ['cli.exit', 'tile-not-opened'],
        ['cli.enter', null],
        ['cli.shell', null],
        ['cli.tile', null],
        ['cli.typing', null],
        ['cli.done', 'typed'],
      ])
      expect(log[0]).toMatchObject({ session: 'B' })
    } finally {
      resetTrace()
    }
  })

  const exits = () =>
    (window as unknown as { __theuthTrace: Array<Record<string, unknown>> }).__theuthTrace.filter((r) => r.k === 'cli.exit')

  test('with the trace on, an id with shell syntax exits with reason unsafe-id before anything else happens', async () => {
    setTrace(true, false)
    try {
      tiling(['A'])
      const { api, client } = fakes()
      expect(await openInCli({ api, client: client as never, sessionId: 'x;rm -rf' })).toBeNull()
      expect(exits()).toMatchObject([{ reason: 'unsafe-id' }])
      expect(api.engine_shell).not.toHaveBeenCalled()
    } finally {
      resetTrace()
    }
  })

  test('with the trace on, another engine selected exits with reason needs-local-engine and says which condition failed', async () => {
    setTrace(true, false)
    try {
      tiling(['A'])
      useEngines.setState({ active: 'peer-9' })
      const { api, client } = fakes()
      expect(await openInCli({ api, client: client as never, sessionId: 'B' })).toBeNull()
      expect(exits()).toMatchObject([{ reason: 'needs-local-engine', localActive: false }])
      expect(api.engine_shell).not.toHaveBeenCalled()
    } finally {
      resetTrace()
    }
  })

  test('with the trace on, a rejected shell records reason exception with the error name only, never its message', async () => {
    setTrace(true, false)
    try {
      tiling(['A'])
      const { api, client } = fakes()
      api.engine_shell.mockRejectedValueOnce(new TypeError('hunter2 refused'))
      expect(await openInCli({ api, client: client as never, sessionId: 'B' })).toBeNull()
      expect(exits()).toMatchObject([{ reason: 'exception', error: 'TypeError' }])
      expect(JSON.stringify((window as unknown as { __theuthTrace: unknown[] }).__theuthTrace)).not.toContain('hunter2')
    } finally {
      resetTrace()
    }
  })

  test('a tile queued for a workspace that never mounted (`pendingDrop`) is not left behind: a toast and nothing typed', async () => {
    // Workspace not mounted and a chat to re-enter through: `openCreatedInPane` queues the tile and navigates; the route never lands.
    useEngines.setState({ active: LOCAL })
    usePanes.setState({ leaves: ['A'], focused: 'A' })
    const navigate = vi.fn()
    const { api, client } = fakes()
    vi.useFakeTimers()
    const done = openInCli({ api, client: client as never, navigate, sessionId: 'B' })
    await vi.advanceTimersByTimeAsync(TILE_READY_MS + 100)
    expect(await done).toBeNull()
    vi.useRealTimers()
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'A' } })
    expect(notifyMock.error).toHaveBeenCalledWith('Could not open the terminal tile.')
    expect(api.shell_input).not.toHaveBeenCalled()
  })

  test('the same queue is flushed when the route does land: the tile opens and the command is typed', async () => {
    usePanes.setState({ leaves: ['A'], focused: 'A' })
    const { api, client } = fakes()
    const navigate = vi.fn(() => void tiling(['A']))
    const term = await openInCli({ api, client: client as never, navigate, sessionId: 'B' })
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', terminalPath(term!))))
    expect(api.shell_input).toHaveBeenCalledTimes(1)
    expect(notifyMock.error).not.toHaveBeenCalled()
  })
})

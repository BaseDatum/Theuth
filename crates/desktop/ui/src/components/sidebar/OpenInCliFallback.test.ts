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

import '@/lib/panes.testing'
import { afterEach, beforeEach, describe, expect, type Mock, test, vi } from 'vitest'

const { notifyMock, invokeMock } = vi.hoisted(() => ({
  notifyMock: Object.assign(vi.fn(), { error: vi.fn() }),
  invokeMock: vi.fn(async (_cmd: string): Promise<unknown> => null),
}))

vi.mock('@/lib/notify', () => ({ notify: notifyMock }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn(), routeWindow: (href: string) => ({ kind: 'page', path: href }) }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<object>()), isDesktop: () => true, container: () => 'macos' }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))

import { LOCAL, useEngines } from '@/link/engines'
import { payloadLeafAndSpec, placeView, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, unmount, untile } from '@/lib/panes.testing'
import { closeAllTiles, closeTile, tileId } from '@/lib/tiles'
import { useConnection } from '@/store/connection'
import { terminalPath, useUserTerminals, type UserTerminal } from '@/store/terminals'
import { createUserTerminal } from './CreateTerminal'
import { openInCli } from './OpenInCli'

const SESSION = '0192c0de-aaaa-7bbb-8ccc-0123456789ab'
const NODE = { id: '', name: 'This machine', self: true, reachable: true, status: 'this machine' }

type Fakes = {
  api: {
    engine_shell: Mock
    shell_input: Mock
    shell_close: Mock
  }
  client: { stream: Mock }
}

function fakes(): Fakes {
  const api = {
    engine_shell: vi.fn(async (_engine?: string | null, shell?: string | null) => ({ engine: 'self-1', shell: shell ?? 'main' })),
    shell_input: vi.fn(async () => null),
    shell_close: vi.fn(async (_shell: string, _engine?: string | null): Promise<unknown> => null),
  }
  const stream = vi.fn(async (_m: string, _p: unknown[], _u: string, onItem: (c: unknown) => void) => {
    queueMicrotask(() => onItem({ type: 'reset', data: 'JCA=', rows: 24, cols: 80 }))
    return async () => {}
  })
  return { api, client: { stream } }
}

const idOf = (t: UserTerminal) => tileId('view', '', terminalPath(t))
const laid = (t: UserTerminal) => usePanes.getState().leaves.includes(tileLeaf(idOf(t)))

describe('closing the tile Open in CLI opened ends its shell', () => {
  let f: Fakes
  beforeEach(() => {
    untile()
    localStorage.clear()
    useUserTerminals.getState().clear()
    notifyMock.error.mockReset()
    invokeMock.mockResolvedValue(null)
    useEngines.setState({ active: LOCAL })
    f = fakes()
    useConnection.setState({ api: f.api as never })
  })
  afterEach(() => {
    untile()
    useConnection.setState({ api: null })
  })

  const cli = async () => {
    tiling(['chat'])
    const term = await openInCli({ api: f.api, client: f.client as never, sessionId: SESSION })
    expect(term).not.toBeNull()
    expect(laid(term!)).toBe(true)
    return term!
  }

  test('closing the tile (its ×, ⌥⌘W: closeTile) ends the shell once, with the tile’s shell and engine, and drops the user-terminal record', async () => {
    const term = await cli()
    closeTile(idOf(term))
    expect(f.api.shell_close).toHaveBeenCalledTimes(1)
    expect(f.api.shell_close).toHaveBeenCalledWith(term.shell, term.engine)
    expect(laid(term)).toBe(false)
    expect(useUserTerminals.getState().terminals).toEqual([])
  })

  test('the tab’s close button (Trellis’s own close, not closeTile) ends the shell too', async () => {
    const term = await cli()
    await usePanes.getState().ws!.close(tileLeaf(idOf(term)))
    expect(laid(term)).toBe(false)
    expect(f.api.shell_close).toHaveBeenCalledTimes(1)
    expect(f.api.shell_close).toHaveBeenCalledWith(term.shell, term.engine)
    expect(useUserTerminals.getState().terminals).toEqual([])
  })

  test('a shell that is not ended is not reopened by Reopen closed tab as a tile on a dead shell', async () => {
    const term = await cli()
    closeTile(idOf(term))
    expect(usePanes.getState().closed.map((c) => c.leaf)).not.toContain(tileLeaf(idOf(term)))
  })

  test('an ordinary New terminal tile closes without ending its shell, and stays in the sidebar list', async () => {
    tiling(['chat'])
    const term = await createUserTerminal(f.api, NODE, undefined, { isMobile: false })
    expect(laid(term)).toBe(true)
    closeTile(idOf(term))
    expect(laid(term)).toBe(false)
    expect(f.api.shell_close).not.toHaveBeenCalled()
    expect(useUserTerminals.getState().terminals).toEqual([term])
  })

  test('a rejected shell_close still closes the tile, drops the record, and toasts nothing', async () => {
    f.api.shell_close.mockRejectedValue(new Error('shell not found'))
    const unhandled = vi.fn()
    process.on('unhandledRejection', unhandled)
    try {
      const term = await cli()
      closeTile(idOf(term))
      for (let i = 0; i < 5; i++) await Promise.resolve()
      expect(f.api.shell_close).toHaveBeenCalledTimes(1)
      expect(laid(term)).toBe(false)
      expect(useUserTerminals.getState().terminals).toEqual([])
      expect(notifyMock.error).not.toHaveBeenCalled()
      expect(unhandled).not.toHaveBeenCalled()
    } finally {
      process.off('unhandledRejection', unhandled)
    }
  })

  test('a remount is not a close: the workspace unmounting, a layout restore and moving the tile between panes end nothing; the flag survives the restore', async () => {
    const term = await cli()
    const leaf = tileLeaf(idOf(term))
    // Moved to another pane of the same layout.
    const { spec } = payloadLeafAndSpec({ kind: 'view', path: terminalPath(term), title: term.name })
    placeView('chat', leaf, 'left', spec)
    expect(laid(term)).toBe(true)
    // Another page (workspace unmounted), then the persisted layout restored.
    unmount()
    tiling(['chat'], { persisted: true })
    expect(laid(term)).toBe(true)
    // The layout stopped tiling (phone width): not the user closing the tile.
    closeAllTiles()
    expect(laid(term)).toBe(false)
    expect(f.api.shell_close).not.toHaveBeenCalled()
  })

  test('on a restored layout the tile still ends its shell when it is closed (the flag is in the persisted tile props)', async () => {
    const term = await cli()
    unmount()
    tiling(['chat'], { persisted: true })
    useUserTerminals.getState().clear() // a reload: the client-side record is gone, the layout is not
    expect(laid(term)).toBe(true)
    closeTile(idOf(term))
    expect(f.api.shell_close).toHaveBeenCalledTimes(1)
    expect(f.api.shell_close).toHaveBeenCalledWith(term.shell, term.engine)
  })
})

import '@/lib/panes.testing'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const { notifyMock, desktop } = vi.hoisted(() => ({ notifyMock: Object.assign(vi.fn(), { error: vi.fn() }), desktop: { on: true } }))

vi.mock('@/lib/notify', () => ({ notify: notifyMock }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn(), routeWindow: (href: string) => ({ kind: 'page', path: href }) }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<object>()), isDesktop: () => desktop.on }))

import { LOCAL, useEngines } from '@/link/engines'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { tileId } from '@/lib/tiles'
import { terminalPath, useUserTerminals } from '@/store/terminals'
import { cliCommand, openInCli } from './OpenInCli'

const SESSION = '0192c0de-aaaa-7bbb-8ccc-0123456789ab'

/** An engine whose one shell exists after `engine_shell`; `client.stream` delivers `chunks` to the subscriber, or nothing. */
function fakes(chunks: object[] = [{ type: 'reset', data: 'JCA=', rows: 24, cols: 80 }]) {
  const order: string[] = []
  const api = {
    engine_shell: vi.fn(async (_engine?: string | null, shell?: string | null) => {
      order.push('engine_shell')
      return { engine: 'self-1', shell: shell ?? 'main' }
    }),
    shell_input: vi.fn(async () => {
      order.push('shell_input')
      return null
    }),
  }
  const off = vi.fn(async () => {})
  const stream = vi.fn(async (_method: string, _params: unknown[], _unsub: string, onItem: (c: unknown) => void) => {
    order.push('stream')
    queueMicrotask(() => chunks.forEach(onItem))
    return off
  })
  return { api, client: { stream }, stream, off, order }
}

describe('cliCommand', () => {
  test('a resume is `t --resume <id>` for ids of [A-Za-z0-9_-]; a new session is plain `t`; anything else is refused', () => {
    expect(cliCommand(SESSION)).toBe(`t --resume ${SESSION}`)
    expect(cliCommand('s_1-A')).toBe('t --resume s_1-A')
    expect(cliCommand(undefined)).toBe('t')
    for (const bad of ['', 'a b', 'x;rm -rf ~', '$(id)', 'a\nb', '../x', "a'b", '`x`']) expect(cliCommand(bad)).toBeNull()
  })
})

describe('openInCli', () => {
  beforeEach(() => {
    untile()
    localStorage.clear()
    useUserTerminals.getState().clear()
    notifyMock.error.mockReset()
    desktop.on = true
    useEngines.setState({ active: LOCAL })
  })
  afterEach(() => {
    vi.useRealTimers()
    untile()
  })

  test('resume: one engine_shell, a terminal tile beside the chat, then shell_input of exactly `t --resume <id>` + Enter once the shell has output', async () => {
    tiling(['chat'])
    const { api, client, stream, off, order } = fakes()
    const term = await openInCli({ api, client: client as never, sessionId: SESSION })

    expect(api.engine_shell).toHaveBeenCalledTimes(1)
    expect(api.engine_shell).toHaveBeenCalledWith(null, term!.shell)
    expect(stream).toHaveBeenCalledTimes(1)
    expect(stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_shell', [term!.shell, null, null, 'self-1'], 'unsubscribe_shell'])
    expect(api.shell_input).toHaveBeenCalledTimes(1)
    expect(api.shell_input).toHaveBeenCalledWith(term!.shell, `t --resume ${SESSION}\r`, null, 'self-1')
    expect(order).toEqual(['engine_shell', 'stream', 'shell_input'])
    expect(off).toHaveBeenCalledTimes(1)
    expect(useUserTerminals.getState().terminals).toEqual([term])
    const leaf = tileLeaf(tileId('view', '', terminalPath(term!)))
    expect(usePanes.getState().leaves).toContain(leaf)
    expect(usePanes.getState().selected).toBe(leaf)
    expect(notifyMock.error).not.toHaveBeenCalled()
  })

  test('new session: plain `t`', async () => {
    tiling(['chat'])
    const { api, client } = fakes()
    await openInCli({ api, client: client as never })
    expect(api.shell_input).toHaveBeenCalledWith(expect.any(String), 't\r', null, 'self-1')
  })

  test('an empty reset is not output: it waits for data, and sends at once when data arrives', async () => {
    tiling(['chat'])
    const { api, client } = fakes([{ type: 'reset', data: '', rows: 24, cols: 80 }, { type: 'data', data: 'JCA=' }])
    await openInCli({ api, client: client as never })
    expect(api.shell_input).toHaveBeenCalledTimes(1)
  })

  test('a shell that never prints is sent to anyway after 3 s, not before', async () => {
    vi.useFakeTimers()
    tiling(['chat'])
    const { api, client } = fakes([])
    const done = openInCli({ api, client: client as never, sessionId: SESSION })
    await vi.advanceTimersByTimeAsync(2900)
    expect(api.shell_input).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(200)
    await done
    expect(api.shell_input).toHaveBeenCalledWith(expect.any(String), `t --resume ${SESSION}\r`, null, 'self-1')
  })

  test('an unsafe id is refused with no call, no terminal and an error toast', async () => {
    tiling(['chat'])
    const { api, client, stream } = fakes()
    expect(await openInCli({ api, client: client as never, sessionId: 'x; rm -rf ~' })).toBeNull()
    expect(api.engine_shell).not.toHaveBeenCalled()
    expect(stream).not.toHaveBeenCalled()
    expect(api.shell_input).not.toHaveBeenCalled()
    expect(useUserTerminals.getState().terminals).toEqual([])
    expect(notifyMock.error).toHaveBeenCalledTimes(1)
  })

  test.each([
    ['a remote engine is selected', () => useEngines.setState({ active: 'peer-9' })],
    ['this container has no engine of its own', () => { desktop.on = false }],
  ])('%s: an error toast and nothing else', async (_name, setup) => {
    tiling(['chat'])
    setup()
    const { api, client } = fakes()
    expect(await openInCli({ api, client: client as never, sessionId: SESSION })).toBeNull()
    expect(api.engine_shell).not.toHaveBeenCalled()
    expect(api.shell_input).not.toHaveBeenCalled()
    expect(notifyMock.error).toHaveBeenCalledTimes(1)
    expect(usePanes.getState().leaves).toEqual(['chat'])
  })

  test('a failed engine_shell toasts the error, opens no tile and types nothing', async () => {
    tiling(['chat'])
    const { api, client } = fakes()
    api.engine_shell.mockRejectedValueOnce(new Error('no pty'))
    expect(await openInCli({ api, client: client as never, sessionId: SESSION })).toBeNull()
    expect(notifyMock.error).toHaveBeenCalledWith('no pty')
    expect(api.shell_input).not.toHaveBeenCalled()
    expect(usePanes.getState().leaves).toEqual(['chat'])
  })
})

describe('openInCli beside terminal tiles that already exist', () => {
  beforeEach(() => {
    untile()
    localStorage.clear()
    useUserTerminals.getState().clear()
    desktop.on = true
    useEngines.setState({ active: LOCAL })
  })
  afterEach(() => untile())

  test('Open in CLI for chat B, after A opened in CLI and a New CLI session tab, still opens B’s tile and types `t --resume B`', async () => {
    tiling(['A'])
    const { api, client } = fakes()
    const a = await openInCli({ api, client: client as never, sessionId: 'A' })
    const fresh = await openInCli({ api, client: client as never })
    expect(api.engine_shell).toHaveBeenCalledTimes(2)
    expect(api.shell_input).toHaveBeenCalledTimes(2)

    usePanes.getState().show('B')
    const b = await openInCli({ api, client: client as never, sessionId: 'B' })

    expect(b).not.toBeNull()
    expect(new Set([a!.shell, fresh!.shell, b!.shell]).size).toBe(3)
    expect(api.engine_shell).toHaveBeenCalledTimes(3)
    expect(api.shell_input).toHaveBeenCalledTimes(3)
    expect(api.shell_input).toHaveBeenLastCalledWith(b!.shell, 't --resume B\r', null, 'self-1')
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', terminalPath(b!))))
    expect(usePanes.getState().selected).toBe(tileLeaf(tileId('view', '', terminalPath(b!))))
  })
})

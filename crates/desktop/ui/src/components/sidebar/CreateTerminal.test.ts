import '@/lib/panes.testing'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const { openPopoutMock, canPopoutMock, notifyMock, meshRef, navigateMock } = vi.hoisted(() => ({
  openPopoutMock: vi.fn(),
  canPopoutMock: vi.fn(() => false),
  notifyMock: vi.fn(),
  meshRef: { data: undefined as unknown },
  navigateMock: vi.fn(),
}))

vi.mock('@/lib/popout', () => ({
  POPOUT: false,
  canPopout: canPopoutMock,
  isPopout: () => false,
  openPopout: openPopoutMock,
  routeWindow: (href: string) => ({ kind: 'page', path: href }),
}))

vi.mock('@/lib/notify', () => ({
  notify: notifyMock,
}))

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigateMock,
}))

import { openViewTile } from '@/components/tiles/open'
import { hasPendingDrop, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { queryKeys } from '@/lib/rpc'
import { tileId } from '@/lib/tiles'
import { RpcError } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { terminalPath, useUserTerminals } from '@/store/terminals'
import {
  CreateTerminalMenu,
  createUserTerminal,
  formatTerminalError,
  openTerminalPane,
  terminalNodes,
} from './CreateTerminal'

describe('terminalNodes', () => {
  test('always includes this machine enabled even when mesh_status has not loaded', () => {
    const nodes = terminalNodes(undefined)
    expect(nodes).toHaveLength(1)
    expect(nodes[0]).toMatchObject({
      self: true,
      reachable: true,
      name: 'This machine',
      status: 'this machine',
    })
  })

  test('lists this machine enabled, reachable peers enabled, and unreachable peers visible and disabled', () => {
    const now = 1_700_000_000_000
    const nodes = terminalNodes(
      {
        self_id: 'self-engine',
        self_name: 'mac-studio',
        peers: [
          {
            id: 'self-engine',
            name: 'mac-studio',
            reachable: true,
            path: 'lan',
            last_seen_ms: now,
          } as never,
          {
            id: 'peer-linux',
            name: 'build-box',
            reachable: true,
            path: 'relay',
            last_seen_ms: now,
          } as never,
          {
            id: 'peer-offline',
            name: 'home-nas',
            reachable: false,
            path: null,
            last_seen_ms: now - 120_000,
          } as never,
        ],
      },
      now,
    )

    expect(nodes.map((n) => ({ id: n.id, name: n.name, self: n.self, reachable: n.reachable }))).toEqual([
      { id: 'self-engine', name: 'mac-studio', self: true, reachable: true },
      { id: 'peer-linux', name: 'build-box', self: false, reachable: true },
      { id: 'peer-offline', name: 'home-nas', self: false, reachable: false },
    ])
    expect(nodes[1]?.status).toBe('via relay')
    expect(nodes[2]?.status).toContain('offline')
  })
})

describe('CreateTerminalMenu rendering', () => {
  test('renders reachable nodes enabled, unreachable peers visible and disabled, and inline monospace alert on error', () => {
    const html = renderToStaticMarkup(
      createElement(CreateTerminalMenu, {
        nodes: [
          { id: 'self-1', name: 'mac-studio', self: true, reachable: true, status: 'this machine' },
          { id: 'peer-1', name: 'build-box', self: false, reachable: true, status: 'LAN' },
          { id: 'peer-2', name: 'home-nas', self: false, reachable: false, status: 'offline 2m ago' },
        ],
        terminals: [{ engine: 'self-1', shell: 'term-abcd', name: 'mac-studio terminal', node: 'mac-studio' }],
        pending: null,
        error: 'connection refused: peer-1',
        onCreate: () => {},
        onOpen: () => {},
      }),
    )

    expect(html).toContain('data-terminal-node="self-1"')
    expect(html).toContain('data-terminal-node="peer-1"')
    expect(html).toContain('data-terminal-node="peer-2" disabled=""')
    expect(html).not.toContain('data-terminal-node="self-1" disabled=""')
    expect(html).not.toContain('data-terminal-node="peer-1" disabled=""')

    expect(html).toContain('role="alert"')
    expect(html).toContain('font-mono')
    expect(html).toContain('connection refused: peer-1')
    expect(notifyMock).not.toHaveBeenCalled()

    expect(html).toContain('data-user-terminal="self-1:term-abcd"')
    expect(html).toContain('mac-studio terminal')
  })
})

describe('openViewTile terminal tab grouping', () => {
  afterEach(() => untile())

  test('openViewTile called twice for two terminals tabs them in the same panel; explicit target+edge still splits', () => {
    const ws = tiling(['a'])
    const id1 = openViewTile({ path: '/terminal/e1/term-1', title: 'mac terminal' })!
    const leaf1 = tileLeaf(id1)
    expect(ws.view(leaf1)!.panelId).not.toBe(ws.view('a')!.panelId)

    usePanes.getState().select('a')
    const id2 = openViewTile({ path: '/terminal/e1/term-2', title: 'mac terminal' })!
    const leaf2 = tileLeaf(id2)
    expect(ws.view(leaf2)!.panelId).toBe(ws.view(leaf1)!.panelId)

    const id3 = openViewTile({ path: '/terminal/e1/term-3', title: 'mac terminal' }, { target: 'a', edge: 'bottom' })!
    const leaf3 = tileLeaf(id3)
    expect(ws.view(leaf3)!.panelId).not.toBe(ws.view(leaf1)!.panelId)
    expect(ws.view(leaf3)!.panelId).not.toBe(ws.view('a')!.panelId)
  })
})

describe('createUserTerminal, openTerminalPane, and older-node errors', () => {
  beforeEach(() => {
    untile()
    localStorage.clear()
    active().qc.clear()
    useUserTerminals.getState().clear()
    openPopoutMock.mockReset()
    canPopoutMock.mockReturnValue(false)
    notifyMock.mockReset()
    navigateMock.mockReset()
    meshRef.data = undefined
  })

  afterEach(() => {
    untile()
    active().qc.clear()
  })

  test('calls api.engine_shell(engine, freshShell), stores terminal, opens workspace pane even when canPopout() is false, and tabs second terminal', async () => {
    const ws = tiling(['a'])
    const engine_shell = vi.fn(async (engine?: string | null, shell?: string | null) => ({
      engine: engine ?? 'self-1',
      shell: shell ?? 'term-1111',
    }))
    const engine_terminal = vi.fn()
    const navigate = vi.fn()

    const node = { id: 'peer-1', name: 'build-box', self: false, reachable: true, status: 'LAN' }
    const created = await createUserTerminal({ engine_shell, engine_terminal } as never, node, navigate)

    expect(engine_shell).toHaveBeenCalledTimes(1)
    expect(engine_shell).toHaveBeenCalledWith('peer-1', created.shell)
    expect(created.shell).not.toBe('main')
    expect(created).toEqual({
      engine: 'peer-1',
      shell: created.shell,
      name: 'build-box terminal',
      node: 'build-box',
    })
    expect(useUserTerminals.getState().terminals).toEqual([created])

    const leaf1 = tileLeaf(tileId('view', '', terminalPath(created)))
    expect(usePanes.getState().leaves).toEqual(['a', leaf1])
    expect(usePanes.getState().selected).toBe(leaf1)
    expect(openPopoutMock).not.toHaveBeenCalled()
    expect(engine_terminal).not.toHaveBeenCalled()
    expect(navigate).not.toHaveBeenCalled()

    usePanes.getState().select('a')
    const second = await createUserTerminal({ engine_shell }, node, navigate)
    expect(second.shell).not.toBe('main')
    expect(second.shell).not.toBe(created.shell)
    const leaf2 = tileLeaf(tileId('view', '', terminalPath(second)))
    expect(ws.view(leaf2)!.panelId).toBe(ws.view(leaf1)!.panelId)
    expect(usePanes.getState().selected).toBe(leaf2)
    expect(useUserTerminals.getState().terminals).toHaveLength(2)
  })

  test('openTerminalPane when ws === null on desktop/iPad enters workspace via pendingDrop; on mobile falls back to /terminal/$engine/$shell', () => {
    active().qc.setQueryData(queryKeys.sessions, [
      { id: 'chat-1', parent: null, desk: null, archived: false },
    ])
    const navigate = vi.fn()
    const term = { engine: 'self-1', shell: 'term-xyz', name: 'mac-studio terminal', node: 'mac-studio' }

    const queued = openTerminalPane(term, navigate, { isMobile: false })
    const expectedLeaf = tileLeaf(tileId('view', '', terminalPath(term)))
    expect(queued).toBe(expectedLeaf)
    expect(hasPendingDrop()).toBe(true)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'chat-1' } })

    tiling(['chat-1'])
    expect(hasPendingDrop()).toBe(false)
    expect(usePanes.getState().leaves).toEqual(['chat-1', expectedLeaf])
    expect(usePanes.getState().selected).toBe(expectedLeaf)

    untile()
    navigate.mockReset()
    const mobileLeaf = openTerminalPane(term, navigate, { isMobile: true })
    expect(mobileLeaf).toBeNull()
    expect(hasPendingDrop()).toBe(false)
    expect(navigate).toHaveBeenCalledWith({
      to: '/terminal/$engine/$shell',
      params: { engine: 'self-1', shell: 'term-xyz' },
      search: { name: 'mac-studio terminal' },
    })
    expect(openPopoutMock).not.toHaveBeenCalled()
  })

  test('formats older-node RPC errors (-32015 / -32601 / Method not found) clearly and does not store terminal', async () => {
    const node = { id: 'peer-old', name: 'old-box', self: false, reachable: true, status: 'LAN' }
    expect(formatTerminalError(new RpcError(-32015, 'peer running older version of Theuth'), node)).toBe(
      'old-box is running an older version of Theuth without terminal support — update Theuth on old-box.',
    )
    expect(formatTerminalError(new RpcError(-32601, 'Method not found'), node)).toBe(
      'old-box is running an older version of Theuth without terminal support — update Theuth on old-box.',
    )
    expect(formatTerminalError(new Error('Method not found'), node)).toBe(
      'old-box is running an older version of Theuth without terminal support — update Theuth on old-box.',
    )

    const engine_shell = vi.fn(async () => {
      throw new RpcError(-32015, 'Method not found on remote peer')
    })
    const navigate = vi.fn()
    await expect(createUserTerminal({ engine_shell }, node, navigate)).rejects.toThrow(
      'old-box is running an older version of Theuth without terminal support — update Theuth on old-box.',
    )
    expect(useUserTerminals.getState().terminals).toEqual([])
    expect(navigate).not.toHaveBeenCalled()
    expect(notifyMock).not.toHaveBeenCalled()
  })

  test('CreateTerminalMenu items (nodes and existing terminals) are drag sources with the right payloads', async () => {
    meshRef.data = {
      self_id: 'self-1',
      self_name: 'mac-studio',
      peers: [{ id: 'peer-1', name: 'build-box', reachable: true, path: 'lan', last_seen_ms: Date.now() }],
    }
    const existing = { engine: 'self-1', shell: 'term-abcd', name: 'mac-studio terminal', node: 'mac-studio' }
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const ptr = (type: string, clientX: number, clientY: number) =>
      Object.assign(
        new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
        { pointerId: 1, pointerType: 'mouse' },
      )
    const dragFrom = async (el: HTMLElement) => {
      usePanes.setState({ drag: null })
      el.setPointerCapture = () => {}
      el.releasePointerCapture = () => {}
      el.hasPointerCapture = () => false
      await act(async () => {
        el.dispatchEvent(ptr('pointerdown', 10, 10))
      })
      await act(async () => {
        el.dispatchEvent(ptr('pointermove', 35, 10))
      })
      const live = usePanes.getState().drag
      await act(async () => {
        el.dispatchEvent(ptr('pointercancel', 35, 10))
      })
      usePanes.setState({ drag: null })
      return live
    }

    try {
      await act(async () => {
        root.render(
          createElement(CreateTerminalMenu, {
            nodes: terminalNodes(meshRef.data as never),
            terminals: [existing],
            pending: null,
            error: null,
            onCreate: () => {},
            onOpen: () => {},
          }),
        )
      })

      const nodeBtn = host.querySelector<HTMLButtonElement>('[data-terminal-node="peer-1"]')!
      const nodeDrag = await dragFrom(nodeBtn)
      expect(nodeDrag?.session).toBe('')
      expect(nodeDrag?.payload).toBeUndefined()
      expect(nodeDrag?.title).toBe('build-box terminal')

      const termBtn = host.querySelector<HTMLButtonElement>('[data-user-terminal="self-1:term-abcd"]')!
      const termDrag = await dragFrom(termBtn)
      expect(termDrag?.payload).toEqual({
        kind: 'view',
        path: terminalPath(existing),
        title: existing.name,
      })
    } finally {
      await act(async () => root.unmount())
      host.remove()
    }
  })
})

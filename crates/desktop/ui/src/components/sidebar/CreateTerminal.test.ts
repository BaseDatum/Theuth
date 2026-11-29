import '@/lib/panes.testing'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const { openPopoutMock, canPopoutMock, notifyMock, meshRef, apiRef, navigateMock } = vi.hoisted(() => ({
  openPopoutMock: vi.fn(),
  canPopoutMock: vi.fn(() => false),
  notifyMock: vi.fn(),
  meshRef: { data: undefined as unknown },
  apiRef: { current: { engine_shell: vi.fn() } as { engine_shell: ReturnType<typeof vi.fn> } },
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

vi.mock('@/components/tasks/queries', () => ({
  useMesh: () => ({ data: meshRef.data }),
}))

vi.mock('@/lib/rpc', async (original) => {
  const actual = await original<typeof import('@/lib/rpc')>()
  return { ...actual, useApi: () => apiRef.current }
})

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigateMock,
}))

import { openViewTile } from '@/components/tiles/open'
import { SidebarProvider } from '@/components/ui/sidebar'
import { hasPendingDrop, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { queryKeys } from '@/lib/rpc'
import { tileId } from '@/lib/tiles'
import { RpcError } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { terminalPath, useUserTerminals } from '@/store/terminals'
import {
  CreateTerminalMenu,
  CreateTerminalRail,
  TerminalsRow,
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

    // All three nodes are visible; only the unreachable peer button has disabled.
    expect(html).toContain('data-terminal-node="self-1"')
    expect(html).toContain('data-terminal-node="peer-1"')
    expect(html).toContain('data-terminal-node="peer-2" disabled=""')
    expect(html).not.toContain('data-terminal-node="self-1" disabled=""')
    expect(html).not.toContain('data-terminal-node="peer-1" disabled=""')

    // Inline error alert in monospace (no toast / notify).
    expect(html).toContain('role="alert"')
    expect(html).toContain('font-mono')
    expect(html).toContain('connection refused: peer-1')
    expect(notifyMock).not.toHaveBeenCalled()

    // Created terminals list is rendered so the owner can reopen them.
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

    // Even when chat is focused/selected, opening a second terminal joins the first terminal panel as a tab.
    usePanes.getState().select('a')
    const id2 = openViewTile({ path: '/terminal/e1/term-2', title: 'mac terminal' })!
    const leaf2 = tileLeaf(id2)
    expect(ws.view(leaf2)!.panelId).toBe(ws.view(leaf1)!.panelId)

    // Explicit target + edge (drag-drop) bypasses groupView and splits at the chosen edge.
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

    // Second terminal on the same node gets a distinct shell id and tabs with the first terminal.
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

    // Desktop / iPad (`isMobile: false`): queues pendingDrop and enters workspace at `/c/chat-1`.
    const queued = openTerminalPane(term, navigate, { isMobile: false })
    const expectedLeaf = tileLeaf(tileId('view', '', terminalPath(term)))
    expect(queued).toBe(expectedLeaf)
    expect(hasPendingDrop()).toBe(true)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'chat-1' } })

    // Mounting the workspace flushes pendingDrop and selects the terminal pane.
    tiling(['chat-1'])
    expect(hasPendingDrop()).toBe(false)
    expect(usePanes.getState().leaves).toEqual(['chat-1', expectedLeaf])
    expect(usePanes.getState().selected).toBe(expectedLeaf)

    // Mobile (`isMobile: true`): falls back directly to `/terminal/$engine/$shell`.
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

  test('failed peer attempt clears pending state in UI and does not block subsequent creation on another node', async () => {
    tiling(['a'])
    meshRef.data = {
      self_id: 'self-1',
      self_name: 'mac-studio',
      peers: [
        { id: 'peer-old', name: 'old-box', reachable: true, path: 'lan', last_seen_ms: Date.now() },
      ],
    }
    const engine_shell = vi
      .fn()
      .mockRejectedValueOnce(new RpcError(-32015, 'Method not found'))
      .mockResolvedValueOnce({ engine: 'self-1', shell: 'term-ok' })
    apiRef.current = { engine_shell }

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    try {
      await act(async () => {
        root.render(createElement(SidebarProvider, { defaultOpen: true }, createElement(TerminalsRow)))
      })
      const trigger = host.querySelector<HTMLButtonElement>('button[aria-label="Terminals"]')!
      expect(trigger.textContent?.trim()).toBe('Terminals')
      await act(async () => {
        trigger.click()
      })
      const oldPeerBtn = document.querySelector<HTMLButtonElement>('[data-terminal-node="peer-old"]')!
      await act(async () => {
        oldPeerBtn.click()
      })
      // Inline error alert shown, and pending cleared so local button is enabled again.
      const alert = document.querySelector('[role="alert"]')
      expect(alert?.textContent).toContain('old-box is running an older version of Theuth without terminal support')
      const localBtn = document.querySelector<HTMLButtonElement>('[data-terminal-node="self-1"]')!
      expect(localBtn.disabled).toBe(false)

      // Subsequent click on local node succeeds.
      await act(async () => {
        localBtn.click()
      })
      expect(engine_shell).toHaveBeenCalledTimes(2)
      expect(useUserTerminals.getState().terminals).toHaveLength(1)
      expect(useUserTerminals.getState().terminals[0]?.engine).toBe('self-1')
    } finally {
      await act(async () => root.unmount())
      host.remove()
    }
  })

  test('CreateTerminalRail renders an accessible Terminals trigger that opens its popover on ArrowRight', async () => {
    meshRef.data = {
      self_id: 'self-1',
      self_name: 'mac-studio',
      peers: [
        { id: 'peer-1', name: 'build-box', reachable: true, path: 'lan', last_seen_ms: Date.now() },
      ],
    }
    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    try {
      await act(async () => {
        root.render(createElement(CreateTerminalRail, { itemClass: 'rail-item', wrap: (t) => t }))
      })
      const trigger = host.querySelector<HTMLButtonElement>('button[aria-label="Terminals"]')!
      expect(trigger).not.toBeNull()
      await act(async () => {
        trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
      })
      expect(document.querySelector('[data-create-terminal-menu]')).not.toBeNull()
    } finally {
      await act(async () => root.unmount())
      host.remove()
    }
  })

  test('CreateTerminalRail and CreateTerminalMenu popover items (nodes and existing terminals) are drag sources with the right payloads', async () => {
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
          createElement(
            'div',
            null,
            createElement(CreateTerminalRail, { itemClass: 'rail-item', wrap: (t) => t }),
            createElement(CreateTerminalMenu, {
              nodes: terminalNodes(meshRef.data as never),
              terminals: [existing],
              pending: null,
              error: null,
              onCreate: () => {},
              onOpen: () => {},
            }),
          ),
        )
      })

      const railBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Terminals"]')!
      const railDrag = await dragFrom(railBtn)
      expect(railDrag?.session).toBe('')
      expect(railDrag?.payload).toBeUndefined()
      expect(railDrag?.title).toBe('New terminal')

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

  test('dragging TerminalsRow does not call engine_shell on start/cancel; calls engine_shell on valid drop and places at dropped (target, edge)', async () => {
    const ws = tiling(['a'])
    meshRef.data = { self_id: 'self-1', self_name: 'mac-studio', peers: [] }
    const engine_shell = vi.fn(async (engine?: string | null, shell?: string | null) => ({
      engine: engine ?? 'self-1',
      shell: shell ?? 'term-drop',
    }))
    apiRef.current = { engine_shell }

    const paneEl = document.createElement('div')
    paneEl.dataset.pane = 'a'
    paneEl.getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 400, right: 400, bottom: 400, x: 0, y: 0, toJSON() {} })
    document.body.appendChild(paneEl)
    const prevFromPoint = document.elementFromPoint

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const ptr = (type: string, x: number, y: number) =>
      new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, button: 0 })

    try {
      await act(async () => {
        root.render(createElement(SidebarProvider, { defaultOpen: true }, createElement(TerminalsRow)))
      })
      const btn = host.querySelector<HTMLButtonElement>('button[aria-label="Terminals"]')!
      btn.setPointerCapture = vi.fn()
      btn.hasPointerCapture = vi.fn(() => false)
      btn.releasePointerCapture = vi.fn()

      // 1) Start drag and cancel -> engine_shell must NOT be called.
      document.elementFromPoint = () => paneEl
      await act(async () => {
        const down = ptr('pointerdown', 10, 10)
        Object.defineProperty(down, 'pointerType', { value: 'mouse' })
        Object.defineProperty(down, 'pointerId', { value: 1 })
        btn.dispatchEvent(down)

        const move = ptr('pointermove', 30, 10)
        Object.defineProperty(move, 'pointerType', { value: 'mouse' })
        Object.defineProperty(move, 'pointerId', { value: 1 })
        btn.dispatchEvent(move)
      })
      expect(usePanes.getState().drag?.title).toBe('New terminal')
      expect(engine_shell).not.toHaveBeenCalled()

      await act(async () => {
        const cancel = ptr('pointercancel', 30, 10)
        Object.defineProperty(cancel, 'pointerType', { value: 'mouse' })
        Object.defineProperty(cancel, 'pointerId', { value: 1 })
        btn.dispatchEvent(cancel)
      })
      expect(usePanes.getState().drag).toBeNull()
      expect(engine_shell).not.toHaveBeenCalled()

      // 2) Drag onto left edge of pane 'a' (x=20 -> fx=0.05 -> 'left') and drop -> calls engine_shell & places left of 'a'.
      await act(async () => {
        const down = ptr('pointerdown', 10, 10)
        Object.defineProperty(down, 'pointerType', { value: 'mouse' })
        Object.defineProperty(down, 'pointerId', { value: 2 })
        btn.dispatchEvent(down)

        const startMove = ptr('pointermove', 20, 200)
        Object.defineProperty(startMove, 'pointerType', { value: 'mouse' })
        Object.defineProperty(startMove, 'pointerId', { value: 2 })
        btn.dispatchEvent(startMove)

        const targetMove = ptr('pointermove', 20, 200)
        Object.defineProperty(targetMove, 'pointerType', { value: 'mouse' })
        Object.defineProperty(targetMove, 'pointerId', { value: 2 })
        btn.dispatchEvent(targetMove)
      })
      expect(usePanes.getState().drag?.target).toMatchObject({ session: 'a', edge: 'left' })
      expect(engine_shell).not.toHaveBeenCalled()

      await act(async () => {
        const up = ptr('pointerup', 20, 200)
        Object.defineProperty(up, 'pointerType', { value: 'mouse' })
        Object.defineProperty(up, 'pointerId', { value: 2 })
        btn.dispatchEvent(up)
      })

      expect(engine_shell).toHaveBeenCalledTimes(1)
      const created = useUserTerminals.getState().terminals[0]!
      const termLeaf = tileLeaf(tileId('view', '', terminalPath(created)))
      // Placed on the LEFT of 'a', so layout order is [termLeaf, 'a'].
      expect(usePanes.getState().leaves).toEqual([termLeaf, 'a'])
      expect(ws.view(termLeaf)!.panelId).not.toBe(ws.view('a')!.panelId)
      expect(usePanes.getState().selected).toBe(termLeaf)
    } finally {
      document.elementFromPoint = prevFromPoint
      paneEl.remove()
      await act(async () => root.unmount())
      host.remove()
    }
  })
})

import '@/lib/panes.testing'
import { afterEach, beforeEach, describe, expect, type Mock, test, vi } from 'vitest'

const { listeners, windowCalls } = vi.hoisted(() => ({
  listeners: new Map<string, (e: { payload: unknown }) => void>(),
  windowCalls: [] as string[],
}))

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, canPopout: () => false, isPopout: () => false, openPopout: vi.fn(), routeWindow: (href: string) => ({ kind: 'page', path: href }) }))
vi.mock('@/lib/platform', async (original) => ({ ...(await original<object>()), isDesktop: () => true, container: () => 'macos' }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }))
vi.mock('@tauri-apps/api/event', () => ({
  emitTo: vi.fn(),
  listen: vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    listeners.set(event, cb)
    return () => void listeners.delete(event)
  }),
}))
// The window the page lives in: ⌥⌘W must never reach it (close / hide / destroy).
vi.mock('@tauri-apps/api/window', () => ({
  Window: class {},
  getCurrentWindow: () => ({
    label: 'main',
    close: async () => void windowCalls.push('close'),
    hide: async () => void windowCalls.push('hide'),
    destroy: async () => void windowCalls.push('destroy'),
  }),
}))

import { LOCAL, useEngines } from '@/link/engines'
import { closeFocusedView, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { onMenuCloseTile } from '@/lib/tauri'
import { tileId } from '@/lib/tiles'
import { useConnection } from '@/store/connection'
import { openInCli } from '@/components/sidebar/OpenInCli'
import { terminalPath, useUserTerminals, type UserTerminal } from '@/store/terminals'

const SESSION = '0192c0de-aaaa-7bbb-8ccc-0123456789ab'
const idOf = (t: UserTerminal) => tileId('view', '', terminalPath(t))
const laid = (leaf: string) => usePanes.getState().leaves.includes(leaf)

type Api = { engine_shell: Mock; shell_input: Mock; shell_close: Mock }
let api: Api
let off: Promise<() => void>

/** The native menu's `menu:close-tile` reaching the webview, as Tauri's `listen` delivers it. */
const pressCloseTile = () => listeners.get('menu:close-tile')!({ payload: null })

beforeEach(async () => {
  untile()
  localStorage.clear()
  useUserTerminals.getState().clear()
  windowCalls.length = 0
  listeners.clear()
  useEngines.setState({ active: LOCAL })
  api = {
    engine_shell: vi.fn(async (_e?: string | null, shell?: string | null) => ({ engine: 'self-1', shell: shell ?? 'main' })),
    shell_input: vi.fn(async () => null),
    shell_close: vi.fn(async (): Promise<unknown> => null),
  }
  useConnection.setState({ api: api as never })
  Object.assign(window, { __TAURI_INTERNALS__: {} })
  off = onMenuCloseTile(closeFocusedView)
  await off
})
afterEach(async () => {
  ;(await off)()
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  untile()
  useConnection.setState({ api: null })
})

const client = {
  stream: vi.fn(async (_m: string, _p: unknown[], _u: string, onItem: (c: unknown) => void) => {
    queueMicrotask(() => onItem({ type: 'reset', data: 'JCA=', rows: 24, cols: 80 }))
    return async () => {}
  }),
}

describe('⌥⌘W from the native macOS menu (menu:close-tile)', () => {
  test('closes the focused Open in CLI tile through the close hook: its shell ends once, its record drops, the window is untouched', async () => {
    const ws = tiling(['chat'])
    const term = await openInCli({ api: api as never, client: client as never, sessionId: SESSION })
    const leaf = tileLeaf(idOf(term!))
    expect(laid(leaf)).toBe(true)
    ws.focus(leaf)
    pressCloseTile()
    await Promise.resolve()
    expect(laid(leaf)).toBe(false)
    expect(laid('chat')).toBe(true)
    expect(api.shell_close).toHaveBeenCalledTimes(1)
    expect(api.shell_close).toHaveBeenCalledWith(term!.shell, term!.engine)
    expect(useUserTerminals.getState().terminals).toEqual([])
    expect(windowCalls).toEqual([])
  })

  test('closes only the focused tile: the chat next to the terminal keeps its place and the shell stays when the chat is the one closed', async () => {
    const ws = tiling(['chat'])
    const term = await openInCli({ api: api as never, client: client as never, sessionId: SESSION })
    const leaf = tileLeaf(idOf(term!))
    ws.focus('chat')
    pressCloseTile()
    await Promise.resolve()
    expect(laid(leaf)).toBe(true)
    expect(api.shell_close).not.toHaveBeenCalled()
  })

  test('does nothing while a dialog holds focus (Trellis’s own key listener would not see the key there)', async () => {
    const ws = tiling(['chat'])
    const term = await openInCli({ api: api as never, client: client as never, sessionId: SESSION })
    const leaf = tileLeaf(idOf(term!))
    ws.focus(leaf)
    const dialog = document.body.appendChild(document.createElement('div'))
    dialog.setAttribute('role', 'dialog')
    const input = dialog.appendChild(document.createElement('input'))
    input.focus()
    pressCloseTile()
    await Promise.resolve()
    expect(laid(leaf)).toBe(true)
    expect(api.shell_close).not.toHaveBeenCalled()
    dialog.remove()
  })

  test('without a workspace (another page) it is a no-op', () => {
    untile()
    expect(closeFocusedView()).toBe(false)
  })
})

import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const {
  backMock,
  navigateMock,
  isPopoutMock,
  closePopoutMock,
  registerNodeTerminalPopoutMock,
  terminalSpy,
  composerSpy,
} = vi.hoisted(() => ({
  backMock: vi.fn(),
  navigateMock: vi.fn(),
  isPopoutMock: vi.fn(() => false),
  closePopoutMock: vi.fn(),
  registerNodeTerminalPopoutMock: vi.fn(),
  terminalSpy: vi.fn(),
  composerSpy: vi.fn(),
}))

vi.mock('@tanstack/react-router', () => ({
  useRouter: () => ({ history: { back: backMock } }),
  useNavigate: () => navigateMock,
}))

vi.mock('@/components/chat/TerminalViewer', () => ({
  Terminal: (props: Record<string, unknown>) => {
    terminalSpy(props)
    return h('div', { 'data-testid': 'terminal-stub', 'data-popped': String(Boolean(props.popped)) })
  },
}))

vi.mock('./TerminalComposer', () => ({
  TerminalComposer: (props: Record<string, unknown>) => {
    composerSpy(props)
    return h('div', { 'data-testid': 'terminal-composer-stub' })
  },
}))

vi.mock('@/lib/owner', () => ({
  useEngineLabel: () => 'mac-studio',
}))

vi.mock('@/lib/popout', () => ({
  isPopout: isPopoutMock,
  closePopout: closePopoutMock,
  popoutLabel: ({ engine, shell }: { engine: string; shell: string }) => `node-terminal:${engine}:${shell}`,
  registerNodeTerminalPopout: registerNodeTerminalPopoutMock,
}))

vi.mock('@/lib/rpc', () => ({
  useApi: () => ({
    engine_shell: vi.fn(() => Promise.resolve()),
    shell_close: vi.fn(() => Promise.resolve()),
  }),
}))

vi.mock('@/lib/tauri', () => ({
  isTauri: () => false,
}))

vi.mock('@/store/connection', () => ({
  useConnection: (sel: (s: { state: string }) => unknown) => sel({ state: 'open' }),
}))

import { InsideTileProvider } from '@/components/tiles/tile-context'
import { SidebarProvider } from '@/components/ui/sidebar'
import { NodeTerminal } from './NodeTerminal'

const origHistoryLength = Object.getOwnPropertyDescriptor(window.history, 'length')

function setHistoryLength(length: number) {
  Object.defineProperty(window.history, 'length', { configurable: true, value: length })
}

async function mount(el: ReactElement) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(el))
  return {
    host,
    unmount: () => act(async () => root.unmount()),
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  isPopoutMock.mockReturnValue(false)
  document.title = 'Initial Title'
  setHistoryLength(2)
})

afterEach(() => {
  document.body.innerHTML = ''
  if (origHistoryLength) Object.defineProperty(window.history, 'length', origHistoryLength)
  else delete (window.history as { length?: number }).length
})

describe('NodeTerminal', () => {
  test('standalone route renders header and Close terminal button that navigates back instead of closing popout', async () => {
    const view = await mount(
      h(SidebarProvider, { open: false }, h(NodeTerminal, { engine: 'eng-1', shell: 'sh-1', name: 'Build Shell' })),
    )

    const header = view.host.querySelector('[data-terminal-header]')
    expect(header).not.toBeNull()
    expect(header?.textContent).toContain('Build Shell')
    expect(header?.querySelector('button[aria-label="Open sidebar"]')).not.toBeNull()

    const closeBtn = header?.querySelector<HTMLButtonElement>('button[aria-label="Close terminal"]')
    expect(closeBtn).not.toBeNull()

    expect(document.title).toBe('Build Shell')
    expect(registerNodeTerminalPopoutMock).not.toHaveBeenCalled()
    expect(terminalSpy).toHaveBeenCalledWith(expect.objectContaining({ popped: false }))
    expect(composerSpy).toHaveBeenCalledWith(
      expect.objectContaining({ engine: 'eng-1', shell: 'sh-1', title: 'Build Shell', popped: false, inTile: false }),
    )

    await act(async () => {
      closeBtn!.click()
    })
    expect(backMock).toHaveBeenCalledTimes(1)
    expect(navigateMock).not.toHaveBeenCalled()
    expect(closePopoutMock).not.toHaveBeenCalled()

    setHistoryLength(1)
    await act(async () => {
      closeBtn!.click()
    })
    expect(navigateMock).toHaveBeenCalledWith({ to: '/new' })
    expect(closePopoutMock).not.toHaveBeenCalled()

    await view.unmount()
  })

  test('inside a tile omits standalone header, does not clobber document.title, and does not register popout', async () => {
    const onTileClose = vi.fn()
    const view = await mount(
      h(InsideTileProvider, {
        onClose: onTileClose,
        children: h(NodeTerminal, { engine: 'eng-1', shell: 'sh-1', name: 'Tile Shell' }),
      }),
    )

    expect(view.host.querySelector('[data-terminal-header]')).toBeNull()
    expect(document.title).toBe('Initial Title')
    expect(registerNodeTerminalPopoutMock).not.toHaveBeenCalled()
    expect(terminalSpy).toHaveBeenCalledWith(expect.objectContaining({ popped: false }))
    expect(composerSpy).toHaveBeenCalledWith(
      expect.objectContaining({ engine: 'eng-1', shell: 'sh-1', title: 'Tile Shell', popped: false, inTile: true }),
    )

    await view.unmount()
  })

  test('popout window omits standalone header, registers popout, and uses closePopout on exited banner Close', async () => {
    isPopoutMock.mockReturnValue(true)
    const view = await mount(h(NodeTerminal, { engine: 'eng-1', shell: 'sh-1', name: 'Popout Shell' }))

    expect(view.host.querySelector('[data-terminal-header]')).toBeNull()
    expect(document.title).toBe('Popout Shell')
    expect(registerNodeTerminalPopoutMock).toHaveBeenCalledWith('node-terminal:eng-1:sh-1', {
      engine: 'eng-1',
      shell: 'sh-1',
    })
    expect(terminalSpy).toHaveBeenCalledWith(expect.objectContaining({ popped: true }))
    expect(composerSpy).toHaveBeenCalledWith(
      expect.objectContaining({ engine: 'eng-1', shell: 'sh-1', title: 'Popout Shell', popped: true, inTile: false }),
    )

    const lastProps = terminalSpy.mock.calls.at(-1)?.[0] as { onExit?: () => void }
    await act(async () => {
      lastProps.onExit?.()
    })
    const closeBtn = Array.from(view.host.querySelectorAll('button')).find((b) => b.textContent === 'Close')
    expect(closeBtn).toBeDefined()
    await act(async () => {
      closeBtn!.click()
    })
    expect(closePopoutMock).toHaveBeenCalledTimes(1)
    expect(backMock).not.toHaveBeenCalled()
    expect(navigateMock).not.toHaveBeenCalled()

    await view.unmount()
  })
})

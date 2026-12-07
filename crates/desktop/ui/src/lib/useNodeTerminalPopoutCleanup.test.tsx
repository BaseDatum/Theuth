import '@/components/settings/test-dom'
import '@/lib/panes.testing'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { popoutLabel, registerNodeTerminalPopout } from '@/lib/popout'
import { useNodeTerminalPopoutCleanup } from '@/lib/useNodeTerminalPopoutCleanup'
import { useUserTerminals } from '@/store/terminals'

const tauri = vi.hoisted(() => ({ closed: null as ((label: string) => void) | null, off: vi.fn() }))
vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<object>()),
  onPopoutClosed: (cb: (label: string) => void) => {
    tauri.closed = cb
    return Promise.resolve(tauri.off)
  },
}))

const term = { engine: 'self-1', shell: 'term-popped', name: 'This machine terminal', node: 'This machine' }
const label = popoutLabel({ kind: 'node-terminal', engine: term.engine, shell: term.shell })
const shellClose = vi.fn(async (_shell: string, _engine: string): Promise<unknown> => null)
const connection = { getState: () => ({ api: { shell_close: shellClose } }) }
let unmount = async () => {}

async function mount(enabled = true) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  function Probe() {
    useNodeTerminalPopoutCleanup(enabled, connection)
    return null
  }
  await act(async () => root.render(h(Probe)))
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
}

beforeEach(() => {
  localStorage.clear()
  shellClose.mockClear()
  tauri.closed = null
  useUserTerminals.setState({ terminals: [term] })
})
afterEach(async () => {
  await unmount()
  useUserTerminals.setState({ terminals: [] })
})

test('a closed popout that owned its shell ends it through endPoppedShell: shell_close(shell, engine) and the sidebar record dropped', async () => {
  registerNodeTerminalPopout(label, { engine: term.engine, shell: term.shell, ownsShell: true })
  await mount()
  tauri.closed!(label)
  expect(shellClose).toHaveBeenCalledTimes(1)
  expect(shellClose).toHaveBeenCalledWith(term.shell, term.engine)
  expect(useUserTerminals.getState().terminals).toEqual([])
})

test('a closed popout that did not own its shell (a plain New terminal) ends nothing and keeps its record', async () => {
  registerNodeTerminalPopout(label, { engine: term.engine, shell: term.shell, ownsShell: false })
  await mount()
  tauri.closed!(label)
  expect(shellClose).not.toHaveBeenCalled()
  expect(useUserTerminals.getState().terminals).toEqual([term])
})

test('disabled (popout or island window, not the main window) listens for nothing', async () => {
  await mount(false)
  expect(tauri.closed).toBeNull()
})

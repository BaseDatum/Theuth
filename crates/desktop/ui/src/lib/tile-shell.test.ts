import '@/lib/panes.testing'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { openStandalonePayload, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { closeTile, tileId } from '@/lib/tiles'
import { cleanupNodeTerminalPopout, popoutLabel, registerNodeTerminalPopout } from '@/lib/popout'
import { endPoppedShell, endShell, keepShellOnClose } from '@/lib/tile-shell'
import { useConnection } from '@/store/connection'
import { terminalPath, useUserTerminals } from '@/store/terminals'

// Shell ids are fresh per terminal (`freshShellId`); `endShell` remembers the ones it ended, so each test gets its own.
let seq = 0
let term = { engine: 'self-1', shell: 'term-0', name: 'This machine terminal', node: 'This machine' }
let path = ''
let id = ''
const shellClose = vi.fn(async (_shell: string, _engine?: string | null): Promise<unknown> => null)
const terminalCancel = vi.fn(async (): Promise<unknown> => null)
const cancelJob = vi.fn(async (): Promise<unknown> => null)

const open = () => {
  useUserTerminals.getState().add(term)
  openStandalonePayload({ kind: 'view', path, title: term.name, endsOnClose: true })
  expect(usePanes.getState().leaves).toContain(tileLeaf(id))
}

beforeEach(() => {
  term = { ...term, shell: `term-${++seq}` }
  path = terminalPath(term)
  id = tileId('view', '', path)
  untile()
  localStorage.clear()
  shellClose.mockReset()
  shellClose.mockResolvedValue(null)
  useUserTerminals.getState().clear()
  terminalCancel.mockClear()
  cancelJob.mockClear()
  useConnection.setState({ api: { shell_close: shellClose, terminal_cancel: terminalCancel, cancel_job: cancelJob } as never })
  tiling(['chat'])
})
afterEach(() => {
  untile()
  useConnection.setState({ api: null })
})

test('Stop (endShell) and then closing the tile end the shell once', async () => {
  open()
  await endShell(term.engine, term.shell)
  closeTile(id)
  expect(shellClose).toHaveBeenCalledTimes(1)
  expect(shellClose).toHaveBeenCalledWith(term.shell, term.engine)
  expect(usePanes.getState().leaves).not.toContain(tileLeaf(id))
  expect(useUserTerminals.getState().terminals).toEqual([])
})

test('ending twice is one cancel', async () => {
  await endShell(term.engine, term.shell)
  await endShell(term.engine, term.shell)
  expect(shellClose).toHaveBeenCalledTimes(1)
})

test('a tile popped out into its window closes here without ending the shell the window now shows', () => {
  open()
  keepShellOnClose(term.engine, term.shell)
  closeTile(id)
  expect(shellClose).not.toHaveBeenCalled()
  expect(usePanes.getState().leaves).not.toContain(tileLeaf(id))
})

test('a pop-out that failed (handed back) leaves the tile ending its shell on close', () => {
  open()
  const back = keepShellOnClose(term.engine, term.shell)
  back()
  closeTile(id)
  expect(shellClose).toHaveBeenCalledTimes(1)
})

test('an ordinary New terminal outlives its tile: closing the tile ends nothing and the terminal stays listed to reopen', () => {
  useUserTerminals.getState().add(term)
  openStandalonePayload({ kind: 'view', path, title: term.name })
  expect(usePanes.getState().leaves).toContain(tileLeaf(id))
  closeTile(id)
  expect(usePanes.getState().leaves).not.toContain(tileLeaf(id))
  expect(shellClose).not.toHaveBeenCalled()
  expect(terminalCancel).not.toHaveBeenCalled()
  expect(cancelJob).not.toHaveBeenCalled()
  expect(useUserTerminals.getState().terminals).toEqual([term])
})

test('closing an Open in CLI tile ends its shell through shell_close only; a plain tile ends nothing, through any of the three calls', () => {
  open()
  closeTile(id)
  expect(shellClose).toHaveBeenCalledTimes(1)
  expect(terminalCancel).not.toHaveBeenCalled()
  expect(cancelJob).not.toHaveBeenCalled()
})

test('an Open in CLI tile popped out: the window owns the shell, so closing the window (popout-closed) ends it once and drops its record; docking the tile ended nothing', () => {
  open()
  // What the tile does on Open in new window (components/tiles/kinds/view.tsx): hand the shell over, mark the window as its owner.
  keepShellOnClose(term.engine, term.shell)
  const label = popoutLabel({ kind: 'node-terminal', engine: term.engine, shell: term.shell })
  registerNodeTerminalPopout(label, { engine: term.engine, shell: term.shell, ownsShell: true })
  closeTile(id)
  expect(shellClose).not.toHaveBeenCalled()
  expect(useUserTerminals.getState().terminals).toEqual([term])
  // The window closes (red button, ×, ⌥⌘W): the main window's `popout-closed` handler.
  const api = { shell_close: shellClose }
  expect(cleanupNodeTerminalPopout(label, (shell, engine) => endPoppedShell(api, shell, engine))).toBe(true)
  expect(shellClose).toHaveBeenCalledTimes(1)
  expect(shellClose).toHaveBeenCalledWith(term.shell, term.engine)
  expect(useUserTerminals.getState().terminals).toEqual([])
})

test('a plain terminal popped out keeps its shell and its record when the window closes', () => {
  useUserTerminals.getState().add(term)
  const label = popoutLabel({ kind: 'node-terminal', engine: term.engine, shell: term.shell })
  registerNodeTerminalPopout(label, { engine: term.engine, shell: term.shell, ownsShell: false })
  expect(cleanupNodeTerminalPopout(label, (shell, engine) => endPoppedShell({ shell_close: shellClose }, shell, engine))).toBe(false)
  expect(shellClose).not.toHaveBeenCalled()
  expect(useUserTerminals.getState().terminals).toEqual([term])
})

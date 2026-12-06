import '@/lib/panes.testing'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { openStandalonePayload, tileLeaf, usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { closeTile, tileId } from '@/lib/tiles'
import { endShell, keepShellOnClose } from '@/lib/tile-shell'
import { useConnection } from '@/store/connection'
import { terminalPath, useUserTerminals } from '@/store/terminals'

// Shell ids are fresh per terminal (`freshShellId`); `endShell` remembers the ones it ended, so each test gets its own.
let seq = 0
let term = { engine: 'self-1', shell: 'term-0', name: 'This machine terminal', node: 'This machine' }
let path = ''
let id = ''
const shellClose = vi.fn(async (_shell: string, _engine?: string | null): Promise<unknown> => null)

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
  useConnection.setState({ api: { shell_close: shellClose } as never })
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
  expect(useUserTerminals.getState().terminals).toEqual([term])
})

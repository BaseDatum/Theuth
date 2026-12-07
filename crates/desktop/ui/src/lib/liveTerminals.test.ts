import { describe, expect, test } from 'vitest'
import type { TerminalInfo } from '@/rpc/bindings/method.agent.output'
import type { UserTerminal } from '@/store/terminals'
import { endNeedsConfirm, mergeLiveTerminals } from './liveTerminals'

const info = (over: Partial<TerminalInfo>): TerminalInfo =>
  ({ id: 'term-a', opener: { kind: 'owner' }, engine: 'mac-1', command: '/bin/zsh -l', name: null, ...over }) as TerminalInfo
const job = info({ id: 'j1', opener: { kind: 'agent', session: 's1' } as never, command: 'npm run dev' })
const live = [info({}), job]

describe('mergeLiveTerminals scopes', () => {
  test("'node-shells' (the Library) lists owner shells only", () => {
    expect(mergeLiveTerminals([], live).map((t) => t.shell)).toEqual(['term-a'])
    expect(mergeLiveTerminals([], live, 'node-shells').map((t) => t.shell)).toEqual(['term-a'])
  })

  test("'all' (the attach picker) also lists the agent's PTY jobs, named name || command || id", () => {
    expect(mergeLiveTerminals([], live, 'all')).toEqual([
      { engine: 'mac-1', shell: 'term-a', name: '/bin/zsh -l', node: 'mac-1' },
      { engine: 'mac-1', shell: 'j1', name: 'npm run dev', node: 'mac-1' },
    ])
  })

  test('local records come first and a listed terminal they name is not repeated, in either scope', () => {
    const local: UserTerminal[] = [{ engine: 'mac-1', shell: 'term-a', name: 'Mine', node: 'Mac' }]
    for (const scope of ['node-shells', 'all'] as const) expect(mergeLiveTerminals(local, live, scope)[0]).toBe(local[0])
    expect(mergeLiveTerminals(local, live, 'all').map((t) => t.shell)).toEqual(['term-a', 'j1'])
  })

  test("a record's '' or 'local' engine and a row carrying this engine's own mesh id are one terminal", () => {
    for (const engine of ['', 'local']) {
      const local: UserTerminal[] = [{ engine, shell: 'term-a', name: 'Mine', node: 'Mac' }]
      expect(mergeLiveTerminals(local, [info({ engine: 'self-1' })], 'node-shells', 'self-1')).toEqual(local)
    }
    expect(mergeLiveTerminals([], [info({ engine: 'self-1' })], 'node-shells', 'self-1')[0]!.engine).toBe('')
  })

  test('another engine with the same shell id is a different terminal', () => {
    const local: UserTerminal[] = [{ engine: '', shell: 'term-a', name: 'Mine', node: 'Mac' }]
    expect(mergeLiveTerminals(local, [info({ engine: 'peer-2' })], 'node-shells', 'self-1')).toHaveLength(2)
  })
})

describe('endNeedsConfirm', () => {
  const plain: UserTerminal = { engine: 'e', shell: 'term-a', name: 'n', node: 'x' }
  test('only a plain local record ends without asking', () => {
    expect(endNeedsConfirm([plain], plain)).toBe(false)
    expect(endNeedsConfirm([{ ...plain, endsOnClose: true }], { ...plain, endsOnClose: true })).toBe(true)
    const main = { ...plain, shell: 'main' }
    expect(endNeedsConfirm([main], main)).toBe(true)
    expect(endNeedsConfirm([], plain)).toBe(true)
  })
})

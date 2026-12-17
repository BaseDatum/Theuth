import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { CompileOutput, DocOpened, Page } from '@/lib/typst-types'
import { DEBOUNCE_MS, TypstDoc, mergePages } from './doc'
import type { TypstDocRpc } from './rpc'

const page = (index: number, hash: string, svg = `<svg>${hash}</svg>`): Page => ({ index, hash, widthPt: 595, heightPt: 842, svg })
const out = (over: Partial<CompileOutput> = {}): CompileOutput => ({
  key: 'k', ok: true, pages: [page(0, 'a')], diagnostics: [], notes: [], slides: false, cached: false, millis: 12, ...over,
})
const opened = (over: Partial<DocOpened> = {}): DocOpened => ({
  session: 's1', artifact: 'call-1', version: 1, name: 'report.typ', source: '= Hi', output: out(), ...over,
})

/** A mock rpc whose `update` calls each wait for the test to settle them, in order. */
function mockRpc(open = opened()) {
  const updates: { session: string; source: string; reply: PromiseWithResolvers<CompileOutput> }[] = []
  const rpc = {
    open: vi.fn(async (_: string) => open),
    update: vi.fn((session: string, source: string) => {
      const reply = Promise.withResolvers<CompileOutput>()
      updates.push({ session, source, reply })
      return reply.promise
    }),
    save: vi.fn(async () => ({ artifact: 'call-2', version: 2 })),
    jump: vi.fn(async () => ({ line: 3, col: 5 })),
    close: vi.fn(async () => null),
    export: vi.fn(async () => ({ artifact: 'call-x', name: 'report.pdf', paths: ['/a/report.pdf'] })),
  } satisfies TypstDocRpc
  return { rpc, updates }
}

const flush = () => vi.advanceTimersByTimeAsync(0)

async function ready(rpc: TypstDocRpc) {
  const doc = new TypstDoc(rpc, { name: 'report.typ', version: 1 })
  await doc.open('call-1', 1)
  return doc
}

beforeEach(() => vi.useFakeTimers())
afterEach(() => vi.useRealTimers())

describe('mergePages', () => {
  test('keeps the previous object for an unchanged hash and fills an empty svg from it', () => {
    const prev = [page(0, 'a'), page(1, 'b')]
    const next = mergePages(prev, [page(0, 'a', ''), page(1, 'c'), page(2, 'b', '')])
    expect(next[0]).toBe(prev[0])
    expect(next[1]!.svg).toBe('<svg>c</svg>')
    // Page `b` moved to index 2: the old picture under the new index.
    expect(next[2]).toEqual({ ...page(2, 'b'), svg: '<svg>b</svg>' })
  })
})

describe('TypstDoc', () => {
  test('open: source, pages and version; close on dispose', async () => {
    const { rpc } = mockRpc()
    const doc = await ready(rpc)
    expect(rpc.open).toHaveBeenCalledWith('call-1')
    expect(doc.view).toMatchObject({ status: 'ready', source: '= Hi', base: '= Hi', version: 1, millis: 12 })
    expect(doc.view.pages.map((p) => p.hash)).toEqual(['a'])
    doc.dispose()
    expect(rpc.close).toHaveBeenCalledWith('s1')
  })

  test('debounces 150 ms and coalesces: one request in flight, the latest text goes next', async () => {
    const { rpc, updates } = mockRpc()
    const doc = await ready(rpc)
    doc.edit('= H')
    doc.edit('= He')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS - 1)
    expect(rpc.update).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(updates.map((u) => u.source)).toEqual(['= He'])
    expect(doc.view.compiling).toBe(true)

    // Typing on while it is out: the debounce fires but nothing else is sent until the reply.
    doc.edit('= Hel')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    doc.edit('= Hell')
    doc.edit('= Hello')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    expect(updates).toHaveLength(1)

    updates[0]!.reply.resolve(out({ pages: [page(0, 'b')] }))
    await flush()
    expect(updates.map((u) => u.source)).toEqual(['= He', '= Hello'])
    updates[1]!.reply.resolve(out({ pages: [page(0, 'c')] }))
    await flush()
    expect(doc.view.pages[0]!.hash).toBe('c')
    expect(doc.view.compiling).toBe(false)
    expect(rpc.update).toHaveBeenCalledTimes(2)
  })

  test('a reply while a newer edit is still debouncing waits for that timer', async () => {
    const { rpc, updates } = mockRpc()
    const doc = await ready(rpc)
    doc.edit('a')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    doc.edit('ab')
    updates[0]!.reply.resolve(out())
    await flush()
    expect(updates).toHaveLength(1)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    expect(updates.map((u) => u.source)).toEqual(['a', 'ab'])
  })

  test('unchanged pages keep their object across a recompile', async () => {
    const { rpc, updates } = mockRpc(opened({ output: out({ pages: [page(0, 'a'), page(1, 'b')] }) }))
    const doc = await ready(rpc)
    const [first, second] = doc.view.pages
    doc.edit('= Hi!')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    updates[0]!.reply.resolve(out({ pages: [page(0, 'a', ''), page(1, 'b2')] }))
    await flush()
    expect(doc.view.pages[0]).toBe(first)
    expect(doc.view.pages[1]).not.toBe(second)
    expect(doc.view.pages[1]!.svg).toBe('<svg>b2</svg>')
  })

  test('a failing compile keeps the last good pages and reports its diagnostics', async () => {
    const { rpc, updates } = mockRpc()
    const doc = await ready(rpc)
    const good = doc.view.pages
    doc.edit('#let = broken')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    const diag = { severity: 'error', message: 'expected pattern', hints: [], file: null, line: 1, col: 6, endLine: 1, endCol: 7 }
    updates[0]!.reply.resolve(out({ ok: false, pages: [], diagnostics: [diag] }))
    await flush()
    expect(doc.view.ok).toBe(false)
    expect(doc.view.pages).toBe(good)
    expect(doc.view.diagnostics).toEqual([diag])

    // A transport failure keeps them too.
    doc.edit('#let x = 1')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    updates[1]!.reply.reject(new Error('socket closed'))
    await flush()
    expect(doc.view.updateError).toBe('socket closed')
    expect(doc.view.pages).toBe(good)
  })

  test('save delivers the pending edit first, then marks the text clean at the new version', async () => {
    const { rpc, updates } = mockRpc()
    const doc = await ready(rpc)
    doc.edit('= Saved')
    const saving = doc.save()
    await flush()
    // The debounce was skipped: the edit went out at once and save waits for its reply.
    expect(updates.map((u) => u.source)).toEqual(['= Saved'])
    expect(rpc.save).not.toHaveBeenCalled()
    updates[0]!.reply.resolve(out())
    await saving
    expect(rpc.save).toHaveBeenCalledWith('s1')
    expect(doc.view).toMatchObject({ base: '= Saved', source: '= Saved', version: 2, saving: false })
  })

  test('another version: reloads a clean editor, holds it for a dirty one', async () => {
    const { rpc } = mockRpc()
    const doc = await ready(rpc)
    rpc.open.mockResolvedValueOnce(opened({ session: 's2', version: 2, source: '= Agent', artifact: 'call-2' }))
    doc.offer({ callId: 'call-2', version: 2, agent: true })
    await flush()
    expect(rpc.close).toHaveBeenCalledWith('s1')
    expect(doc.view).toMatchObject({ source: '= Agent', version: 2, pending: null })

    doc.edit('= Mine')
    doc.offer({ callId: 'call-3', version: 3, agent: true })
    expect(doc.view.pending).toEqual({ callId: 'call-3', version: 3, agent: true })
    expect(rpc.open).toHaveBeenCalledTimes(2)
    // Our own version (e.g. the event for a save) and stale agent versions are no news.
    doc.offer({ callId: 'call-2', version: 2, agent: true })
    doc.offer({ callId: 'call-1', version: 1, agent: true })
    expect(doc.view.pending?.version).toBe(3)

    rpc.open.mockResolvedValueOnce(opened({ session: 's3', version: 3, source: '= Agent 2', artifact: 'call-3' }))
    doc.reload()
    await flush()
    expect(rpc.open).toHaveBeenLastCalledWith('call-3')
    expect(doc.view).toMatchObject({ source: '= Agent 2', base: '= Agent 2', version: 3, pending: null })
  })

  test('a reply for a closed session is dropped', async () => {
    const { rpc, updates } = mockRpc()
    const doc = await ready(rpc)
    doc.edit('x')
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    rpc.open.mockResolvedValueOnce(opened({ session: 's2', version: 2, source: 'fresh', output: out({ pages: [page(0, 'z')] }) }))
    await doc.open('call-2', 2)
    updates[0]!.reply.resolve(out({ pages: [page(0, 'stale')] }))
    await flush()
    expect(doc.view.pages[0]!.hash).toBe('z')
  })

  test('jump and export go to the open session', async () => {
    const { rpc } = mockRpc()
    const doc = await ready(rpc)
    expect(await doc.jump(0, 10, 20)).toEqual({ line: 3, col: 5 })
    expect(rpc.jump).toHaveBeenCalledWith('s1', 0, 10, 20)
    await doc.export('png', 1)
    expect(rpc.export).toHaveBeenCalledWith('s1', 'png', 1)
  })
})

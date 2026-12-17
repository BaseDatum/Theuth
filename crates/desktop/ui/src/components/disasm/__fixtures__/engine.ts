// A stand-in engine for tests and the dev fixture, answering from envelopes captured from the real `binary` format
// over crates/formats-binary/tests/fixtures (`<file>.json`: `[{req, res}]`, the request and the tool's reply). Lists
// are filtered by `pattern` and cut at `max_rows` as the engine does; a disasm page is the captured full sweep of the
// section sliced from `address` for `count` rows (the engine decodes linearly, so a page from an instruction boundary
// of the sweep is the same rows); hexdump pages slice the captured 64 KiB dump; `resolve` maps through `sections`.

import type { CallTool, ToolReply } from '../api'

export interface Captured {
  req: { file: string; tool: string; args: Record<string, unknown>; max_rows?: number }
  res: ToolReply
}

export interface FakeEngine {
  call: CallTool
  /** Every request, in order: the paging tests read it. */
  calls: { name: string; args: Record<string, unknown> }[]
  misses: string[]
}

type Rows = Record<string, unknown>[]
const err = (content: string): ToolReply => ({ content, is_error: true, structured: null })
const ok = (summary: unknown, truncated = false): ToolReply => ({ content: '', is_error: false, structured: { format: 'binary', op: 'query', summary, outputs: [], truncated } })

export function fakeEngine(captured: readonly Captured[], opts: { delay?: number } = {}): FakeEngine {
  const calls: FakeEngine['calls'] = []
  const misses: string[] = []
  const find = (tool: string, pred: (a: Record<string, unknown>) => boolean) => captured.find((c) => c.req.tool === tool && pred(c.req.args))
  const summaryOf = (c: Captured | undefined) => (c?.res.structured as { summary: Record<string, unknown> } | null)?.summary
  const answer = (name: string, all: Record<string, unknown>): ToolReply => {
    const a = (all.args ?? {}) as Record<string, unknown>
    const max = typeof all.max_rows === 'number' ? all.max_rows : 500
    const arch = a.arch
    const same = (x: Record<string, unknown>) => x.arch === arch
    if (name === 'file_inspect') return find('file_inspect', same)?.res ?? miss(`inspect ${String(arch)}`)
    const kind = String(a.kind)
    const pattern = typeof a.pattern === 'string' ? new RegExp(a.pattern) : null
    if (['functions', 'symbols', 'sections', 'imports', 'exports', 'strings'].includes(kind)) {
      const c = find('file_query', (x) => same(x) && x.kind === kind && x.pattern === undefined)
      if (!c) return miss(kind)
      if (c.res.is_error) return c.res
      const s = summaryOf(c)!
      const rows = (s.rows as Rows).filter((r) => !pattern || (kind === 'strings' ? pattern.test(String(r.text)) : Object.values(r).some((v) => pattern.test(String(v)))))
      return ok({ ...s, total: rows.length, rows: rows.slice(0, max) }, rows.length > max)
    }
    if (kind === 'disasm' && a.function !== undefined) {
      return find('file_query', (x) => same(x) && x.kind === 'disasm' && x.function === a.function)?.res ?? miss(`wat ${String(a.function)}`)
    }
    if (kind === 'disasm') {
      // Sweeps were captured from the section start and from every function start (a sweep from the section start
      // can desync in padding); the latest start at or before `address` whose rows hold it answers.
      const sweeps = captured
        .filter((c) => c.req.tool === 'file_query' && same(c.req.args) && c.req.args.kind === 'disasm' && c.req.args.section === a.section && (c.req.args.syntax ?? 'intel') === (a.syntax ?? 'intel') && c.req.args.function === undefined)
        .sort((x, y) => (BigInt(String(y.req.args.address)) > BigInt(String(x.req.args.address)) ? 1 : -1))
      const want = BigInt(String(a.address))
      const c = sweeps.find((x) => BigInt(String(x.req.args.address)) <= want && (summaryOf(x)!.rows as Rows).some((r) => r.addr === a.address))
      if (!c) return err(`file_query /fixtures (format binary): bad arguments: fixture has no instruction at ${String(a.address)} in ${String(a.section)}`)
      const s = summaryOf(c)!
      const full = s.rows as Rows
      const from = full.findIndex((r) => r.addr === a.address)
      const count = Number(a.count ?? 64)
      const rows = full.slice(from, from + count)
      const more = from + count < full.length
      return ok(
        {
          ...s,
          start: a.address,
          end: more ? full[from + count]!.addr : s.end,
          instructions: rows.length,
          more,
          ...(more ? { next_address: full[from + count]!.addr } : { next_address: undefined }),
          rows: rows.slice(0, max),
        },
        rows.length > max,
      )
    }
    if (kind === 'cfg') {
      const syn = (x: Record<string, unknown>) => (x.syntax ?? null) === (a.syntax ?? null)
      const c = a.symbol
        ? find('file_query', (x) => same(x) && x.kind === 'cfg' && x.symbol === a.symbol && syn(x))
        : find('file_query', (x) => same(x) && x.kind === 'cfg' && x.address === a.address && x.section === a.section && syn(x))
      return c?.res ?? miss(`cfg ${String(a.symbol ?? a.address)}`)
    }
    if (kind === 'hexdump') {
      const c = find('file_query', (x) => same(x) && x.kind === 'hexdump')
      if (!c) return miss('hexdump')
      const s = summaryOf(c)!
      const off = Number(BigInt(String(a.offset ?? '0x0')))
      const len = Number(a.length ?? 256)
      const size = Number(s.file_size)
      const rows = (s.rows as Rows).filter((r) => {
        const o = Number(BigInt(String(r.offset)))
        return o >= off && o < off + len
      })
      const end = Math.min(size, off + len)
      return ok({ kind: 'hexdump', offset: `0x${off.toString(16)}`, length: Math.max(0, end - off), file_size: size, rows, ...(end < off + len ? { note: 'stopped at end of file' } : {}) })
    }
    if (kind === 'resolve') {
      const sc = summaryOf(find('file_query', (x) => same(x) && x.kind === 'sections'))
      const secs = ((sc?.rows ?? []) as { name: string; addr: string; size: string; offset: string; kind: string }[]).filter((s) => s.offset)
      if (a.offset !== undefined) {
        const o = BigInt(String(a.offset))
        const s = secs.find((x) => BigInt(x.offset) <= o && o < BigInt(x.offset) + BigInt(x.size))
        if (!s) return ok({ kind: 'resolve', offset: a.offset, section: null })
        return ok({ kind: 'resolve', address: `0x${(BigInt(s.addr) + o - BigInt(s.offset)).toString(16)}`, section: s.name, offset: a.offset })
      }
      return miss('resolve by address')
    }
    return miss(kind)
  }
  const miss = (what: string): ToolReply => {
    misses.push(what)
    return err(`fixture: not captured: ${what}`)
  }
  const call: CallTool = async (name, args) => {
    calls.push({ name, args })
    if (opts.delay) {
      const { promise, resolve } = Promise.withResolvers<void>()
      setTimeout(resolve, opts.delay)
      await promise
    }
    return answer(name, args)
  }
  return { call, calls, misses }
}

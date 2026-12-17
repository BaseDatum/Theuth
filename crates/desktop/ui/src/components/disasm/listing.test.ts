import { describe, expect, test } from 'vitest'
import demoExe from './__fixtures__/demo_exe.json'
import demoFat from './__fixtures__/demo-fat.json'
import wasm from './__fixtures__/demo_wasm.json'
import helloCom from './__fixtures__/hello_com.json'
import libdemo from './__fixtures__/libdemo-x64_so.json'
import { type Captured, fakeEngine } from './__fixtures__/engine'
import { BinaryError, binaryClient, classify, type FunctionRow, type SectionRow, shortMessage } from './api'
import { binaryClass } from './detect'
import { FunctionIndex, History, Listing, parseGoto, sectOf, sectionAt } from './listing'

const summary = <T>(cap: unknown, arch: string | undefined, kind: string): T => {
  const c = (cap as Captured[]).find((x) => x.req.args.kind === kind && x.req.args.arch === arch && x.req.args.pattern === undefined)!
  return (c.res.structured as { summary: T }).summary
}

function setup(cap: unknown, arch?: string, page?: number) {
  const eng = fakeEngine(cap as Captured[])
  const client = binaryClient(eng.call, '/fixtures/bin', arch)
  const fns = new FunctionIndex(summary<{ rows: FunctionRow[] }>(cap, arch, 'functions').rows)
  const sections = summary<{ rows: SectionRow[] }>(cap, arch, 'sections').rows.map(sectOf)
  const listing = new Listing(client, fns, sections, { syntax: 'intel', page })
  return { eng, client, fns, sections, listing }
}

const insnAddrs = (l: Listing) => l.state.lines.flatMap((x) => (x.kind === 'insn' ? [x.row.addr] : []))

/** The `BinaryError` a call rejects with. */
async function failure(p: Promise<unknown>): Promise<BinaryError> {
  const e = await p.then(
    () => null,
    (x: unknown) => x,
  )
  if (!(e instanceof BinaryError)) throw new Error(`expected a BinaryError, got ${String(e)}`)
  return e
}

describe('transport', () => {
  test('every call carries the path, format binary, the slice and max_rows >= count', async () => {
    const { eng, listing } = setup(demoFat, 'x86_64', 16)
    await listing.open('__text')
    const c = eng.calls.at(-1)!
    expect(c.name).toBe('file_query')
    expect(c.args).toMatchObject({ path: '/fixtures/bin', format: 'binary', max_rows: 16, args: { kind: 'disasm', format: 'rows', section: '__text', address: '0x100000600', count: 16, syntax: 'intel', arch: 'x86_64' } })
  })

  test('engine failures keep their class and a readable message', async () => {
    const com = binaryClient(fakeEngine(helloCom as Captured[]).call, '/fixtures/hello.com')
    const e = await failure(com.query({ kind: 'imports' }))
    expect(e.kind).toBe('parse error')
    expect(shortMessage(e.message)).toBe('Unknown file magic')
    const w = binaryClient(fakeEngine(wasm as Captured[]).call, '/fixtures/demo.wasm')
    expect((await failure(w.query({ kind: 'cfg', include_insns: true, symbol: 'classify' }, 2000))).kind).toBe('unsupported')
    expect((await failure(w.query({ kind: 'disasm', function: '0' }))).kind).toBe('bad arguments')
    expect(classify('session_call_tool: unknown tool file_query')).toBe('unavailable')
  })

  test('a rejected RPC (no such method, transport) is unavailable, not a parse error', async () => {
    const c = binaryClient(async () => Promise.reject(new Error('Method not found')), '/x')
    expect((await failure(c.inspect())).kind).toBe('unavailable')
  })
})

describe('FunctionIndex', () => {
  const fns = new FunctionIndex(summary<{ rows: FunctionRow[] }>(libdemo, undefined, 'functions').rows)
  test('labels, previous start and the function under an address', () => {
    expect(fns.labelsAt('.text', 0x1370n).map((f) => f.name)).toEqual(['classify'])
    expect(fns.labelsAt('.text', 0x1372n)).toEqual([])
    expect(fns.prevStart('.text', 0x13b0n)).toBe(0x13a8n)
    expect(fns.prevStart('.text', 0x1370n)).toBeUndefined()
    expect(fns.containing('.text', 0x1399n)?.name).toBe('classify')
    // classify is 50 bytes: 0x13a2..0x13a8 is padding between functions.
    expect(fns.containing('.text', 0x13a4n)).toBeUndefined()
    expect(fns.byName('demo_main')?.addr).toBe(0x13b0n)
  })
})

describe('Listing paging', () => {
  test('pages forward through a stripped section without ever asking for more than a page', async () => {
    const { eng, listing } = setup(demoExe, undefined, 512)
    await listing.open('.text')
    expect(insnAddrs(listing)).toHaveLength(512)
    expect(listing.state.atStart).toBe(true)
    expect(listing.state.atEnd).toBe(false)
    expect(listing.state.warning).toMatch(/linear sweep/)
    while (!listing.state.atEnd) await listing.forward()
    const addrs = insnAddrs(listing)
    expect(addrs).toHaveLength(1969)
    expect(new Set(addrs).size).toBe(1969)
    const pages = eng.calls.map((c) => c.args.args).filter((a) => typeof a === 'object' && a !== null && 'kind' in a && a.kind === 'disasm')
    // Never more than a page, and each page starts where the previous one ended (`next_address`).
    expect(pages).toEqual(['0x140001000', addrs[512], addrs[1024], addrs[1536]].map((address) => expect.objectContaining({ address, count: 512 })))
    expect(await listing.forward()).toBe(0)
  })

  test('backward fills from the previous function start, labels included, and stops at the section start', async () => {
    const { listing } = setup(demoFat, 'x86_64', 64)
    await listing.open('__text', 0x100000620n)
    expect(listing.state.lines[0]).toMatchObject({ kind: 'label', names: ['_classify'] })
    expect(listing.state.atStart).toBe(false)
    const added = await listing.backward()
    expect(added).toBeGreaterThan(0)
    const lines = listing.state.lines
    expect(lines[0]).toMatchObject({ kind: 'label', names: ['_main'], addr: '0x100000600' })
    // The prepended rows end exactly where the window began.
    const at = lines.findIndex((l) => l.kind === 'label' && l.names[0] === '_classify')
    expect(at).toBe(added)
    expect(listing.state.atStart).toBe(true)
    expect(listing.state.first).toBe(0x100000600n)
    expect(await listing.backward()).toBe(0)
  })

  test('backward in a stripped binary decodes from the section start up to the window', async () => {
    const { eng, listing } = setup(demoExe, undefined, 64)
    await listing.open('.text', 0x140001440n)
    const added = await listing.backward()
    const addrs = insnAddrs(listing)
    expect(addrs[0]).toBe('0x140001000')
    expect(addrs[added]).toBe('0x140001440')
    const back = eng.calls.at(-1)!.args
    expect(back.args).toMatchObject({ address: '0x140001000', count: 0x440 })
    expect(back.max_rows).toBe(0x440)
  })

  test('a sweep that steps over a function start through padding resyncs there, so every function gets its label', async () => {
    // Mach-O x86_64: `_main` ends at 0x10000061c and the sweep decodes the padding as `add [rbp+48h], dl` across
    // 0x100000620, the first byte of `_classify`.
    const { eng, listing } = setup(demoFat, 'x86_64', 512)
    await listing.open('__text')
    while (!listing.state.atEnd) await listing.forward()
    const labels = listing.state.lines.flatMap((l) => (l.kind === 'label' ? [`${l.names.join(',')}@${l.addr}`] : []))
    expect(labels).toEqual(['_main@0x100000600', '_classify@0x100000620', '_greet@0x100000660', '_demo_main@0x100000670'])
    const starts = eng.calls.map((c) => c.args.args).flatMap((a) => (typeof a === 'object' && a !== null && 'address' in a ? [a.address] : []))
    expect(starts).toContain('0x100000620')
    // Addresses only ever increase down the listing.
    const addrs = insnAddrs(listing).map((a) => BigInt(a))
    expect(addrs.every((a, i) => i === 0 || a > addrs[i - 1]!)).toBe(true)
  })

  test('indexOf and has find instructions inside the window only', async () => {
    const { listing } = setup(libdemo, undefined, 512)
    await listing.open('.text')
    const i = listing.indexOf(0x1370n)
    expect(listing.state.lines[i]).toMatchObject({ kind: 'label', names: ['classify'] })
    expect(listing.state.lines[listing.indexOf(0x1370n, false)]).toMatchObject({ kind: 'insn' })
    // Inside a 2-byte instruction maps to it.
    expect(listing.state.lines[listing.indexOf(0x1373n)]).toMatchObject({ row: { addr: '0x1372' } })
    expect(listing.has('.text', 0x13b0n)).toBe(true)
    expect(listing.has('.plt', 0x13c0n)).toBe(false)
    expect(listing.indexOf(0x2000n)).toBe(-1)
  })

  test('a reply that lands after a newer open is dropped', async () => {
    const eng = fakeEngine(libdemo as Captured[], { delay: 20 })
    const fns = new FunctionIndex(summary<{ rows: FunctionRow[] }>(libdemo, undefined, 'functions').rows)
    const sections = summary<{ rows: SectionRow[] }>(libdemo, undefined, 'sections').rows.map(sectOf)
    const l = new Listing(binaryClient(eng.call, '/x'), fns, sections, { syntax: 'intel' })
    const a = l.open('.text')
    const b = l.open('.plt')
    await Promise.all([a, b])
    expect(l.state.section).toBe('.plt')
    expect(insnAddrs(l)[0]).toBe('0x13c0')
  })

  test('the AT&T syntax reaches the engine and comes back in the rows', async () => {
    const eng = fakeEngine(libdemo as Captured[])
    const fns = new FunctionIndex(summary<{ rows: FunctionRow[] }>(libdemo, undefined, 'functions').rows)
    const sections = summary<{ rows: SectionRow[] }>(libdemo, undefined, 'sections').rows.map(sectOf)
    const l = new Listing(binaryClient(eng.call, '/x'), fns, sections, { syntax: 'att' })
    await l.open('.text')
    expect(l.state.syntax).toBe('att')
    expect(l.state.lines.find((x) => x.kind === 'insn')).toMatchObject({ row: { addr: '0x1370', text: expect.stringMatching(/%edi/) } })
  })
})

describe('go to and history', () => {
  const fns = new FunctionIndex(summary<{ rows: FunctionRow[] }>(libdemo, undefined, 'functions').rows)
  test('parses addresses, offsets, relative moves and symbols', () => {
    expect(parseGoto('0x1370', fns)).toEqual({ kind: 'address', addr: 0x1370n })
    expect(parseGoto('13a8h', fns)).toEqual({ kind: 'address', addr: 0x13a8n })
    expect(parseGoto('13b0', fns)).toEqual({ kind: 'address', addr: 0x13b0n })
    expect(parseGoto('o:0x370', fns)).toEqual({ kind: 'offset', offset: 0x370n })
    expect(parseGoto('+0x10', fns, 0x1370n)).toEqual({ kind: 'address', addr: 0x1380n })
    expect(parseGoto('-0x10', fns, 0x8n)).toBeNull()
    expect(parseGoto('greet', fns)).toEqual({ kind: 'symbol', name: 'greet' })
    // A hex-looking word that names a function is the function.
    const odd = new FunctionIndex([{ name: 'add', raw_name: 'add', addr: '0x10', size: '4', section: '.text', offset: '0x10', kind: 'function' }])
    expect(parseGoto('add', odd)).toEqual({ kind: 'symbol', name: 'add' })
    expect(parseGoto('  ', fns)).toBeNull()
  })

  test('sectionAt prefers code sections, as the engine does', () => {
    const sections = summary<{ rows: SectionRow[] }>(libdemo, undefined, 'sections').rows.map(sectOf)
    expect(sectionAt(sections, 0x1399n)?.name).toBe('.text')
    expect(sectionAt(sections, 0x13c4n)?.name).toBe('.plt')
    expect(sectionAt(sections, 0x350n)?.name).toBe('.rodata')
    expect(sectionAt(sections, 0x9999999n)).toBeUndefined()
  })

  test('History pops in reverse, skips repeats and stays bounded', () => {
    const h = new History(3)
    h.push(null)
    h.push({ section: '.text', addr: '0x1' })
    h.push({ section: '.text', addr: '0x1' })
    h.push({ section: '.text', addr: '0x2' })
    expect(h.size).toBe(2)
    h.push({ section: '.text', addr: '0x3' })
    h.push({ section: '.text', addr: '0x4' })
    expect(h.size).toBe(3)
    expect(h.back()).toEqual({ section: '.text', addr: '0x4' })
    expect(h.back()).toEqual({ section: '.text', addr: '0x3' })
    expect(h.back()).toEqual({ section: '.text', addr: '0x2' })
    expect(h.back()).toBeUndefined()
  })
})

describe('binaryClass', () => {
  test('known executables open, ambiguous names probe, documents do not', () => {
    expect(binaryClass('/tmp/libdemo-x64.so')).toBe('yes')
    expect(binaryClass('libfoo.so.1.2')).toBe('yes')
    expect(binaryClass('demo.exe')).toBe('yes')
    expect(binaryClass('demo.wasm')).toBe('yes')
    expect(binaryClass('hello.com')).toBe('probe')
    expect(binaryClass('/usr/bin/ls')).toBe('probe')
    expect(binaryClass('a', 'application/x-mach-binary')).toBe('yes')
    expect(binaryClass('report.docx')).toBe('no')
    expect(binaryClass('notes.constructor')).toBe('no')
    expect(binaryClass('.bashrc')).toBe('no')
  })
})

// The linear listing's data layer, apart from React: pages of `disasm` rows over one section, loaded forward with
// `next_address` and backward from the previous known function start (x86 cannot decode backwards), labels at
// function starts, the go-to parser and the Back stack. Never more than one page per request (contract: paging).

import { type BinaryClient, BinaryError, big, type DisasmPage, type DisasmRow, type FunctionRow, hex, type SectionRow } from './api'

/** Instructions per forward page. */
export const PAGE = 512
/** The engine's hard cap per call. */
export const MAX_COUNT = 20_000

export interface Fn {
  name: string
  raw: string
  addr: bigint
  size: bigint
  section: string
}

export interface Sect {
  name: string
  addr: bigint
  size: bigint
  offset: bigint | null
  code: boolean
}

export const sectOf = (r: SectionRow): Sect => ({
  name: r.name,
  addr: big(r.addr) ?? 0n,
  size: big(r.size) ?? 0n,
  offset: big(r.offset),
  code: r.kind === 'code',
})

/** Function starts by section, sorted: labels, the backward page start, the function under an address. */
export class FunctionIndex {
  readonly all: Fn[]
  readonly #by = new Map<string, Fn[]>()
  readonly #names = new Map<string, Fn>()

  constructor(rows: readonly FunctionRow[]) {
    this.all = rows.flatMap((r) => {
      const addr = big(r.addr)
      if (addr === null || r.kind !== 'function') return []
      return [{ name: r.name, raw: r.raw_name ?? r.name, addr, size: big(r.size) ?? 0n, section: r.section ?? '' }]
    })
    for (const f of this.all) {
      const list = this.#by.get(f.section) ?? []
      list.push(f)
      this.#by.set(f.section, list)
      for (const n of [f.name, f.raw]) if (!this.#names.has(n)) this.#names.set(n, f)
    }
    for (const list of this.#by.values()) list.sort((a, b) => (a.addr < b.addr ? -1 : a.addr > b.addr ? 1 : 0))
  }

  /** The last function in `section` starting at or before `addr` (with `strict`, strictly before). */
  #floor(section: string, addr: bigint, strict: boolean): Fn | undefined {
    const list = this.#by.get(section)
    if (!list) return undefined
    let lo = 0
    let hi = list.length
    while (lo < hi) {
      const mid = (lo + hi) >> 1
      const a = list[mid]!.addr
      if (strict ? a < addr : a <= addr) lo = mid + 1
      else hi = mid
    }
    return lo > 0 ? list[lo - 1] : undefined
  }

  /** The functions starting exactly at `addr` in `section` (aliases share a start). */
  labelsAt(section: string, addr: bigint): Fn[] {
    const f = this.#floor(section, addr, false)
    if (!f || f.addr !== addr) return []
    return (this.#by.get(section) ?? []).filter((x) => x.addr === addr)
  }

  /** The greatest function start in `section` strictly below `addr`. */
  prevStart(section: string, addr: bigint): bigint | undefined {
    return this.#floor(section, addr, true)?.addr
  }

  /** The function covering `addr` (a zero-size symbol covers up to the next start). */
  containing(section: string, addr: bigint): Fn | undefined {
    const f = this.#floor(section, addr, false)
    if (!f) return undefined
    if (f.size > 0n) return addr < f.addr + f.size ? f : undefined
    return f
  }

  /** Function starts of `section` strictly inside `(lo, hi)`, ascending. */
  startsIn(section: string, lo: bigint, hi: bigint): bigint[] {
    return (this.#by.get(section) ?? []).filter((f) => f.addr > lo && f.addr < hi).map((f) => f.addr)
  }

  byName(name: string): Fn | undefined {
    return this.#names.get(name) ?? this.#names.get(`_${name}`) ?? this.all.find((f) => f.name.toLowerCase() === name.toLowerCase())
  }
}

export type Line =
  | { kind: 'label'; key: string; addr: string; names: string[] }
  | { kind: 'insn'; key: string; row: DisasmRow }

export interface ListingState {
  section: string | null
  lines: Line[]
  /** First loaded instruction's address; `null` before the first page. */
  first: bigint | null
  /** Where the next forward page starts; `null` at the section's end. */
  next: bigint | null
  atStart: boolean
  atEnd: boolean
  loading: 'open' | 'forward' | 'backward' | null
  error: BinaryError | null
  arch: string | null
  syntax: string | null
  /** The engine's linear-sweep warning (shown while the listing is not bounded by a symbol). */
  warning: string | null
  /** e.g. the relocatable-object note. */
  note: string | null
}

export const EMPTY_LISTING: ListingState = {
  section: null,
  lines: [],
  first: null,
  next: null,
  atStart: false,
  atEnd: false,
  loading: null,
  error: null,
  arch: null,
  syntax: null,
  warning: null,
  note: null,
}

export interface ListingOptions {
  syntax?: string
  mode?: string
  page?: number
}

/** End address (exclusive) of one row. */
export const rowEnd = (r: DisasmRow): bigint => (big(r.addr) ?? 0n) + BigInt(r.bytes.length / 2)

/**
 * One section's listing window. `open` resets it at an address; `forward` / `backward` grow it one page at a time.
 * Concurrent growth calls are dropped (one in flight), and a reply that lands after a newer `open` is discarded.
 */
export class Listing {
  #state: ListingState = EMPTY_LISTING
  #subs = new Set<() => void>()
  #gen = 0
  readonly page: number

  constructor(
    readonly client: BinaryClient,
    readonly fns: FunctionIndex,
    readonly sections: readonly Sect[],
    readonly opts: ListingOptions = {},
  ) {
    this.page = opts.page ?? PAGE
  }

  get state(): ListingState {
    return this.#state
  }

  subscribe = (fn: () => void): (() => void) => {
    this.#subs.add(fn)
    return () => this.#subs.delete(fn)
  }

  getSnapshot = (): ListingState => this.#state

  #set(next: Partial<ListingState>) {
    this.#state = { ...this.#state, ...next }
    for (const s of this.#subs) s()
  }

  sect(name: string | null): Sect | undefined {
    return name === null ? undefined : this.sections.find((s) => s.name === name)
  }

  #args(section: string, address: bigint, count: number): Record<string, unknown> {
    return {
      kind: 'disasm',
      format: 'rows',
      section,
      address: hex(address),
      count,
      ...(this.opts.syntax ? { syntax: this.opts.syntax } : {}),
      ...(this.opts.mode ? { mode: this.opts.mode } : {}),
    }
  }

  /**
   * One page from `address`, resynchronised at function starts: a linear sweep through padding or data can step over
   * the next function's first byte; the page then ends before that start and the next one begins exactly there.
   */
  async #page(section: string, address: bigint, count: number): Promise<{ p: DisasmPage; rows: DisasmRow[]; next: bigint | null }> {
    const p = (await this.client.query<DisasmPage>(this.#args(section, address, count), count)).summary
    let rows = p.rows ?? []
    let next = p.more ? big(p.next_address ?? null) : null
    const last = rows.at(-1)
    if (last) {
      const starts = new Set(rows.map((r) => r.addr))
      const missed = this.fns.startsIn(section, address, rowEnd(last)).find((f) => !starts.has(hex(f)))
      if (missed !== undefined) {
        rows = rows.filter((r) => (big(r.addr) ?? 0n) < missed)
        next = missed
      }
    }
    return { p, rows, next }
  }

  /** Rows → lines, a label line before each function start. */
  lines(section: string, rows: readonly DisasmRow[]): Line[] {
    const out: Line[] = []
    for (const row of rows) {
      const a = big(row.addr)
      const labels = a === null ? [] : this.fns.labelsAt(section, a)
      if (labels.length) out.push({ kind: 'label', key: `l${row.addr}`, addr: row.addr, names: labels.map((f) => f.name) })
      out.push({ kind: 'insn', key: `i${row.addr}`, row })
    }
    return out
  }

  #meta(p: DisasmPage): Partial<ListingState> {
    return {
      arch: p.arch ?? null,
      syntax: p.syntax ?? null,
      warning: p.bounded_by === 'symbol' ? null : (p.warning ?? null),
      note: p.note ?? null,
    }
  }

  /** Show `section` from `address` (default: its start). */
  async open(section: string, address?: bigint): Promise<void> {
    const gen = ++this.#gen
    const s = this.sect(section)
    const at = s && address !== undefined && address < s.addr ? s.addr : (address ?? s?.addr ?? 0n)
    this.#set({ ...EMPTY_LISTING, section, loading: 'open' })
    try {
      const { p, rows, next } = await this.#page(section, at, this.page)
      if (gen !== this.#gen) return
      this.#set({
        ...this.#meta(p),
        section: p.section ?? section,
        lines: this.lines(section, rows),
        first: rows.length ? big(rows[0]!.addr) : at,
        next,
        atStart: s ? at <= s.addr : false,
        atEnd: next === null,
        loading: null,
      })
    } catch (e) {
      if (gen !== this.#gen) return
      this.#set({ loading: null, error: e instanceof BinaryError ? e : new BinaryError('other', String(e)) })
    }
  }

  /** Append the next page. */
  async forward(): Promise<number> {
    const st = this.#state
    if (st.loading || st.atEnd || st.next === null || st.section === null) return 0
    const gen = this.#gen
    const section = st.section
    this.#set({ loading: 'forward' })
    try {
      const { rows, next } = await this.#page(section, st.next, this.page)
      if (gen !== this.#gen) return 0
      const add = this.lines(section, rows)
      this.#set({ lines: [...this.#state.lines, ...add], next, atEnd: next === null, loading: null })
      return add.length
    } catch (e) {
      if (gen !== this.#gen) return 0
      this.#set({ loading: null, error: e instanceof BinaryError ? e : new BinaryError('other', String(e)) })
      return 0
    }
  }

  /**
   * Prepend what lies between the previous function start (else the section start) and the first loaded
   * instruction; resolves to the number of lines added (the caller keeps the scroll position by that many rows).
   */
  async backward(): Promise<number> {
    const st = this.#state
    if (st.loading || st.atStart || st.first === null || st.section === null) return 0
    const section = st.section
    const first = st.first
    const s = this.sect(section)
    const prev = this.fns.prevStart(section, first)
    // A symbol starting before its section (Mach-O's `__mh_execute_header`) clamps to the section start.
    const from = prev !== undefined && s && prev < s.addr ? s.addr : (prev ?? s?.addr)
    if (from === undefined || from >= first) {
      this.#set({ atStart: true })
      return 0
    }
    const gen = this.#gen
    this.#set({ loading: 'backward' })
    try {
      const rows: DisasmRow[] = []
      let at = from
      // Each instruction is at least one byte: `first - at` instructions always reach `first`.
      while (at < first) {
        const count = Number(first - at > BigInt(MAX_COUNT) ? BigInt(MAX_COUNT) : first - at)
        const page = await this.#page(section, at, count)
        if (gen !== this.#gen) return 0
        const got = page.rows.filter((r) => (big(r.addr) ?? first) < first)
        rows.push(...got)
        if (!got.length || page.next === null || page.next >= first || got.length < page.rows.length) break
        at = page.next
      }
      const add = this.lines(section, rows)
      this.#set({
        lines: [...add, ...this.#state.lines],
        first: rows.length ? big(rows[0]!.addr) : first,
        atStart: from <= (s?.addr ?? from),
        loading: null,
      })
      return add.length
    } catch (e) {
      if (gen !== this.#gen) return 0
      this.#set({ loading: null, error: e instanceof BinaryError ? e : new BinaryError('other', String(e)) })
      return 0
    }
  }

  /** Line index of the instruction covering `addr` (its label when it starts a function); -1 when not loaded. */
  indexOf(addr: bigint, label = true): number {
    const lines = this.#state.lines
    let lo = 0
    let hi = lines.length
    // Lines are in address order; labels share their instruction's address and sit first.
    while (lo < hi) {
      const mid = (lo + hi) >> 1
      const l = lines[mid]!
      const a = big(l.kind === 'insn' ? l.row.addr : l.addr) ?? 0n
      if (a <= addr) lo = mid + 1
      else hi = mid
    }
    let i = lo - 1
    if (i < 0) return -1
    const at = lines[i]!
    if (at.kind === 'insn' && rowEnd(at.row) <= addr && i === lines.length - 1) return -1
    if (label && i > 0 && lines[i - 1]!.kind === 'label' && at.kind === 'insn' && big(at.row.addr) === addr) i -= 1
    return i
  }

  /** Whether `addr` of `section` is inside the loaded window. */
  has(section: string, addr: bigint): boolean {
    const st = this.#state
    if (st.section !== section || st.first === null || addr < st.first) return false
    const lastInsn = [...st.lines].reverse().find((l) => l.kind === 'insn')
    return lastInsn !== undefined && lastInsn.kind === 'insn' && addr < rowEnd(lastInsn.row)
  }
}

/** One place in the binary the Back stack returns to. */
export interface Loc {
  section: string
  addr: string
}

/** Back stack (Backspace): `go` pushes where the user was, `back` pops it. Bounded so it never grows forever. */
export class History {
  #stack: Loc[] = []
  constructor(readonly max = 200) {}
  push(from: Loc | null): void {
    if (!from) return
    const top = this.#stack.at(-1)
    if (top && top.section === from.section && top.addr === from.addr) return
    this.#stack.push(from)
    if (this.#stack.length > this.max) this.#stack.shift()
  }
  back(): Loc | undefined {
    return this.#stack.pop()
  }
  get size(): number {
    return this.#stack.length
  }
}

export type Goto = { kind: 'address'; addr: bigint } | { kind: 'offset'; offset: bigint } | { kind: 'symbol'; name: string }

/**
 * The go-to box: `0x1130` / `1130h` → address, `o:0x530` / `off 0x530` → file offset, `+0x10` / `-8` relative to
 * `here`, a bare hex word → address unless a known function has that exact name, anything else → a symbol.
 */
export function parseGoto(input: string, fns: Pick<FunctionIndex, 'byName'>, here?: bigint | null): Goto | null {
  const s = input.trim()
  if (!s) return null
  const off = /^(?:o:|off(?:set)?\s+|@)\s*(0x[0-9a-f]+|[0-9]+)$/i.exec(s)
  if (off) return { kind: 'offset', offset: big(off[1]!)! }
  const rel = /^([+-])\s*(0x[0-9a-f]+|[0-9]+)$/i.exec(s)
  if (rel && here != null) {
    const d = big(rel[2]!)!
    const a = rel[1] === '+' ? here + d : here - d
    return a >= 0n ? { kind: 'address', addr: a } : null
  }
  if (/^0x[0-9a-f]+$/i.test(s)) return { kind: 'address', addr: BigInt(s) }
  const h = /^([0-9a-f]+)h$/i.exec(s)
  if (h && !fns.byName(s)) return { kind: 'address', addr: BigInt(`0x${h[1]}`) }
  if (/^[0-9a-f]+$/i.test(s) && !fns.byName(s)) return { kind: 'address', addr: BigInt(`0x${s}`) }
  return { kind: 'symbol', name: s }
}

/** The section of `sections` holding `addr` (code sections first, as the engine's `section_of`). */
export function sectionAt(sections: readonly Sect[], addr: bigint): Sect | undefined {
  const inside = (s: Sect) => s.addr <= addr && addr < s.addr + (s.size > 0n ? s.size : 1n)
  return sections.find((s) => s.code && inside(s)) ?? sections.find(inside)
}

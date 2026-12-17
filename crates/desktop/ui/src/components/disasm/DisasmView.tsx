// The disassembly tile (T-856): a binary's sections, functions, imports and exports on the left; a paged, virtualised
// linear listing, the function's CFG, a hex view, strings and the header on the right. Everything comes from the
// engine's `file_inspect` / `file_query` tools (docs/design/disasm-tile-contract.md); nothing executes the binary.
// Keys: g go to · / search · Esc closes go-to · ↑↓ move · Enter follows a target · Backspace goes back.

import { useQueryClient } from '@tanstack/react-query'
import { useVirtualizer } from '@tanstack/react-virtual'
import { ArrowLeft, Binary, CornerDownRight, ListTree, LocateFixed, RotateCw, Search, X } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { type BinaryClient, BinaryError, big, binaryClient, type CallTool, type DisasmRow, type FunctionRow, hex, type Inspect, type NamedRow, type SectionRow, shortMessage, type StringRow } from './api'
import { GraphPane } from './GraphPane'
import { HexPane } from './HexPane'
import { binaryKey, type FunctionsResult, SIDE_ROWS, STRING_ROWS, useCfg, useFunctions, useInspect, useListing, useListingState, useNamed, useSections, useStrings, useWat, type WatResult } from './hooks'
import { FunctionIndex, History, type Line, type Listing, type ListingState, type Loc, parseGoto, type Sect, sectionAt, sectOf } from './listing'
import { flowTone, spacedBytes, splitInsn } from './tone'

const ROW = 20
const X86 = ['x86-64', 'x86', 'x86-16']
const SYNTAXES = ['intel', 'att', 'masm', 'nasm']
type Tab = 'listing' | 'graph' | 'hex' | 'strings' | 'info'
type Side = 'functions' | 'sections' | 'imports' | 'exports'
const TABS: { id: Tab; label: string }[] = [
  { id: 'listing', label: 'Listing' },
  { id: 'graph', label: 'Graph' },
  { id: 'hex', label: 'Hex' },
  { id: 'strings', label: 'Strings' },
  { id: 'info', label: 'Info' },
]
const SIDES: { id: Side; label: string }[] = [
  { id: 'functions', label: 'Functions' },
  { id: 'sections', label: 'Sections' },
  { id: 'imports', label: 'Imports' },
  { id: 'exports', label: 'Exports' },
]

const errText = (e: unknown): string => (e instanceof BinaryError ? shortMessage(e.message) : e instanceof Error ? e.message : String(e))
/** Regex-escaped literal for the engine's `pattern`. */
const literal = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

export interface DisasmViewProps {
  /** `session_call_tool` bound to the owning session. */
  call: CallTool
  /** Cache scope (the session id). */
  scope: string
  /** Absolute path on the engine. */
  path: string
  /** Shown only when the probe parses (an extensionless or ambiguous name); otherwise `fallback` replaces the view. */
  probe?: boolean
  /** What to draw when the file is not a binary this view reads (the download card). */
  fallback?: ReactNode
  className?: string
  /** Initial tab (the dev fixture's screenshots). */
  initialTab?: Tab
  /** Initial location: a symbol name or address. */
  initialGoto?: string
}

/** The file's header first: a fat Mach-O picks its slice, a probe that does not parse falls back. */
export function DisasmView(p: DisasmViewProps) {
  const [picked, setArch] = useState<string | undefined>(undefined)
  const base = useMemo(() => binaryClient(p.call, p.path), [p.call, p.path])
  const head = useInspect(p.scope, base)
  // A universal Mach-O: every call names its slice (the engine's default one until the user picks another).
  const arch = picked ?? head.data?.slice ?? head.data?.slices?.[0]?.arch
  const client = useMemo(() => (arch ? binaryClient(p.call, p.path, arch) : base), [p.call, p.path, arch, base])
  const sliced = useInspect(p.scope, client)
  if (head.error) {
    const e = head.error
    if (p.probe && p.fallback && e instanceof BinaryError && (e.kind === 'parse error' || e.kind === 'bad arguments' || e.kind === 'unavailable')) return <>{p.fallback}</>
    return (
      <div className={cn('flex flex-col', p.className)}>
        <p className="m-4 rounded-lg bg-danger-bg px-3 py-2 font-mono text-xs text-danger wrap-anywhere" role="alert">
          {errText(e)}
        </p>
        {p.fallback}
      </div>
    )
  }
  const info = sliced.data ?? (arch ? undefined : head.data)
  if (!info) {
    return (
      <div className={cn('flex flex-col gap-2 p-4', p.className)} aria-busy="true">
        {[70, 50, 85, 40, 60].map((w) => (
          <div key={w} className="h-3 animate-pulse rounded bg-layer-2" style={{ width: `${w}%` }} />
        ))}
      </div>
    )
  }
  const slices = head.data?.slices ?? []
  return (
    <Viewer
      key={arch ?? ''}
      {...p}
      client={client}
      info={info}
      slices={slices.map((s) => s.arch)}
      arch={arch}
      setArch={slices.length > 1 ? setArch : undefined}
    />
  )
}

function Viewer(
  p: DisasmViewProps & { client: BinaryClient; info: Inspect; slices: string[]; arch: string | undefined; setArch?: (a: string) => void },
) {
  const { client, info, scope } = p
  const qc = useQueryClient()
  const wasm = info.container === 'wasm'
  const x86 = X86.includes(info.arch)
  const arm32 = info.arch === 'arm'
  const [syntax, setSyntax] = useState('intel')
  const [mode, setMode] = useState('')
  const [bytes, setBytes] = useState(true)
  const [tab, setTab] = useState<Tab>(p.initialTab ?? 'listing')
  const [side, setSide] = useState<Side>('functions')
  const [query, setQuery] = useState('')
  const [allSymbols, setAllSymbols] = useState(false)
  const [gotoOpen, setGotoOpen] = useState(false)
  const [gotoText, setGotoText] = useState('')
  const [gotoErr, setGotoErr] = useState<string | null>(null)
  const [status, setStatus] = useState<string | null>(null)
  const [narrow, setNarrow] = useState(false)
  const [sideOpen, setSideOpen] = useState(false)
  const [sel, setSel] = useState<Loc | null>(null)
  const [hexFocus, setHexFocus] = useState<number | null>(null)
  const [hexMark, setHexMark] = useState<[number, number] | null>(null)
  const [wasmFn, setWasmFn] = useState<string | null>(null)
  const [backs, setBacks] = useState(0)
  const history = useRef(new History())
  const root = useRef<HTMLDivElement>(null)
  const gotoInput = useRef<HTMLInputElement>(null)
  const searchInput = useRef<HTMLInputElement>(null)

  const fnQ = useFunctions(scope, client, true)
  const allQ = useFunctions(scope, client, allSymbols && !wasm, true)
  const sectQ = useSections(scope, client, true)
  const fns = useMemo(() => (fnQ.data ? new FunctionIndex(fnQ.data.rows) : fnQ.error ? new FunctionIndex([]) : null), [fnQ.data, fnQ.error])
  const sections = useMemo(() => (sectQ.data ? sectQ.data.rows.map(sectOf) : sectQ.error ? [] : null), [sectQ.data, sectQ.error])
  const opts = useMemo(() => ({ syntax: x86 ? syntax : undefined, mode: mode || undefined }), [x86, syntax, mode])
  const listing = useListing(client, wasm ? null : fns, sections, opts)
  const st = useListingState(listing)

  useEffect(() => {
    const el = root.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(([e]) => setNarrow((e?.contentRect.width ?? 1000) < 720))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  /** Show `loc`: in the listing for code (re-opened when outside the loaded window), the hex view for data. `from` is
  * what Back returns to (default: the selection; a followed operand passes its own row), `null` pushes nothing. */
  const show = useCallback(
    (loc: Loc, from: Loc | null | undefined = undefined) => {
      if (!listing || !sections) return
      const addr = big(loc.addr)
      if (addr === null) return
      const s = sections.find((x) => x.name === loc.section)
      if (from !== null) {
        history.current.push(from ?? sel)
        setBacks(history.current.size)
      }
      setGotoErr(null)
      if (s && !s.code) {
        const off = s.offset !== null ? Number(s.offset + (addr - s.addr)) : null
        setSel(loc)
        setHexFocus(off)
        setHexMark(off !== null ? [off, off + 1] : null)
        setTab('hex')
        return
      }
      setSel(loc)
      if (!listing.has(loc.section, addr)) {
        const fn = fns?.containing(loc.section, addr)
        void listing.open(loc.section, fn && fn.addr <= addr ? fn.addr : addr)
      }
      setTab((t) => (t === 'graph' ? 'graph' : 'listing'))
    },
    [listing, sections, fns, sel],
  )

  // The first place: `initialGoto`, else the entry point, else the first function, else the first code section.
  const started = useRef(false)
  useEffect(() => {
    if (!listing || !sections || !fns || wasm) return
    if (started.current) {
      // A new listing (the syntax or mode changed) re-reads the place on screen, from its function's start.
      const a = sel ? big(sel.addr) : null
      if (!sel || a === null) return
      const fn = fns.containing(sel.section, a)
      void listing.open(sel.section, fn && fn.addr <= a ? fn.addr : a)
      return
    }
    started.current = true
    const entry = big(info.entry ?? null)
    const at = entry !== null && entry > 0n ? sectionAt(sections, entry) : undefined
    // A function whose start lies inside its own code section (Mach-O's `__mh_execute_header` does not).
    const inside = (f: { section: string; addr: bigint }) => sections.some((s) => s.code && s.name === f.section && s.addr <= f.addr && f.addr < s.addr + s.size)
    const firstFn = fns.all.filter(inside).sort((a, b) => (a.addr < b.addr ? -1 : 1))[0]
    const code = sections.find((s) => s.code)
    const fallback = (): Loc | null =>
      at?.code && entry !== null ? { section: at.name, addr: hex(entry) } : firstFn ? { section: firstFn.section, addr: hex(firstFn.addr) } : code ? { section: code.name, addr: hex(code.addr) } : null
    const go = async () => {
      const want = p.initialGoto ? await resolveGoto(p.initialGoto) : null
      const loc = want && 'section' in want ? want : fallback()
      if (loc) {
        show(loc, null)
        // The first place never moves the user off the tab they opened on.
        setTab(p.initialTab ?? 'listing')
      } else setStatus('no code section with file bytes')
    }
    void go()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [listing, sections, fns, wasm])

  useEffect(() => {
    if (!wasm || wasmFn !== null || !fnQ.data) return
    const first = fnQ.data.rows.find((r) => r.kind === 'defined') ?? fnQ.data.rows[0]
    if (first) setWasmFn(first.index ?? first.name)
  }, [wasm, wasmFn, fnQ.data])

  /** `parseGoto` against the engine: a location, or `{error}`. */
  const resolveGoto = useCallback(
    async (text: string): Promise<Loc | { error: string } | null> => {
      if (!fns || !sections) return null
      const here = sel ? big(sel.addr) : null
      const g = parseGoto(text, fns, here)
      if (!g) return null
      try {
        if (g.kind === 'address') {
          const cur = sel ? sections.find((s) => s.name === sel.section) : undefined
          const s = cur && cur.addr <= g.addr && g.addr < cur.addr + cur.size ? cur : sectionAt(sections, g.addr)
          return s ? { section: s.name, addr: hex(g.addr) } : { error: `${hex(g.addr)} is not inside any section` }
        }
        if (g.kind === 'offset') {
          const r = await client.query<{ address?: string; section: string | null }>({ kind: 'resolve', offset: hex(g.offset) })
          if (r.summary.section && r.summary.address) return { section: r.summary.section, addr: r.summary.address }
          return { error: `file offset ${hex(g.offset)} is not inside a section` }
        }
        const f = fns.byName(g.name)
        if (f) return { section: f.section, addr: hex(f.addr) }
        const r = await client.query<{ rows: FunctionRow[] }>({ kind: 'symbols', pattern: `^_?${literal(g.name)}$` }, 50)
        const hit = r.summary.rows.find((x) => x.addr && x.section)
        if (hit) return { section: hit.section!, addr: hit.addr! }
        return { error: `no symbol named ${JSON.stringify(g.name)}` }
      } catch (e) {
        return { error: errText(e) }
      }
    },
    [fns, sections, sel, client],
  )

  const submitGoto = async () => {
    const r = await resolveGoto(gotoText)
    if (!r) return
    if ('error' in r) {
      setGotoErr(r.error)
      return
    }
    setGotoOpen(false)
    setGotoText('')
    show(r)
    root.current?.focus()
  }

  /** Follow a row's direct target (Enter, a click on the operand). */
  const follow = useCallback(
    (row: DisasmRow) => {
      const t = big(row.target ?? null)
      if (t === null || !sections) return
      const cur = sel ? sections.find((s) => s.name === sel.section) : undefined
      const s = cur && cur.addr <= t && t < cur.addr + cur.size ? cur : sectionAt(sections, t)
      if (!s) {
        setStatus(`${row.target} is outside every section${row.note ? ` (${row.note})` : ''}`)
        return
      }
      // Back returns to the row that was followed (its click selects it in the same event).
      show({ section: s.name, addr: hex(t) }, sel ? { section: sel.section, addr: row.addr } : undefined)
    },
    [sections, sel, show],
  )

  const back = useCallback(() => {
    const to = history.current.back()
    setBacks(history.current.size)
    if (to) show(to, null)
  }, [show])

  // The function under the cursor drives the Graph tab.
  const selAddr = sel ? big(sel.addr) : null
  const curFn = sel && selAddr !== null ? fns?.containing(sel.section, selAddr) : undefined
  const cfgTarget = tab !== 'graph' || wasm || !sel ? null : curFn ? { symbol: curFn.raw } : { section: sel.section, address: sel.addr }
  const cfgQ = useCfg(scope, client, cfgTarget, opts)
  const wat = useWat(scope, client, wasm && tab === 'listing' ? wasmFn : null)

  const lines = st.lines
  const selIndex = useMemo(() => (listing && selAddr !== null && sel?.section === st.section ? listing.indexOf(selAddr, false) : -1), [listing, selAddr, sel, st.section, lines])
  const selRow = selIndex >= 0 && lines[selIndex]?.kind === 'insn' ? (lines[selIndex] as Extract<Line, { kind: 'insn' }>).row : null

  const move = (d: number) => {
    if (!listing || !lines.length) return
    let i = Math.max(0, Math.min(lines.length - 1, (selIndex < 0 ? 0 : selIndex) + d))
    while (lines[i]?.kind === 'label' && i + Math.sign(d) >= 0 && i + Math.sign(d) < lines.length) i += Math.sign(d)
    const l = lines[i]
    if (l?.kind === 'insn' && st.section) setSel({ section: st.section, addr: l.row.addr })
    if (i > lines.length - 40) void listing.forward()
    if (i < 40) void listing.backward()
  }

  const onKey = (e: React.KeyboardEvent) => {
    const t = e.target as HTMLElement
    const typing = t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable
    if (e.key === 'Escape' && gotoOpen) {
      e.preventDefault()
      setGotoOpen(false)
      setGotoErr(null)
      root.current?.focus()
      return
    }
    if (typing || e.metaKey || e.ctrlKey || e.altKey) return
    if (e.key === 'g') {
      e.preventDefault()
      setGotoOpen(true)
      requestAnimationFrame(() => gotoInput.current?.focus())
    } else if (e.key === '/') {
      e.preventDefault()
      if (narrow) setSideOpen(true)
      requestAnimationFrame(() => searchInput.current?.focus())
    } else if (e.key === 'Backspace') {
      e.preventDefault()
      back()
    } else if (tab === 'listing' && !wasm && (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'PageDown' || e.key === 'PageUp')) {
      e.preventDefault()
      move(e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : e.key === 'PageDown' ? 20 : -20)
    } else if (e.key === 'Enter' && selRow?.target) {
      e.preventDefault()
      follow(selRow)
    }
  }

  const loc = sel && sections ? describe(sel, sections, curFn?.name, selRow) : null
  const refresh = () => void qc.invalidateQueries({ queryKey: binaryKey(scope, client.path, client.arch) }).then(() => sel && listing?.open(sel.section, big(sel.addr) ?? undefined))
  const sidePane = (
    <SidePane
      scope={scope}
      client={client}
      info={info}
      side={side}
      setSide={setSide}
      query={query}
      setQuery={setQuery}
      inputRef={searchInput}
      functions={allSymbols && !wasm ? allQ : fnQ}
      allSymbols={allSymbols}
      setAllSymbols={wasm ? undefined : setAllSymbols}
      sectionsRows={sectQ.data?.rows}
      current={wasm ? wasmFn : (curFn?.name ?? null)}
      onFunction={(r) => {
        if (wasm) setWasmFn(r.index ?? r.name)
        else if (r.addr && r.section) show({ section: r.section, addr: r.addr })
        if (wasm) setTab('listing')
        setSideOpen(false)
      }}
      onSection={(r) => {
        const s = sectOf(r)
        if (wasm || !s.code) {
          setHexFocus(s.offset !== null ? Number(s.offset) : 0)
          setHexMark(null)
          setTab('hex')
        } else show({ section: s.name, addr: hex(s.addr) })
        setSideOpen(false)
      }}
      onAddress={(addr) => {
        const a = big(addr)
        const s = a !== null && sections ? sectionAt(sections, a) : undefined
        if (s && a !== null) show({ section: s.name, addr: hex(a) })
        else setStatus(`${addr} is not inside any section`)
        setSideOpen(false)
      }}
    />
  )

  return (
    <div
      ref={root}
      tabIndex={0}
      onKeyDown={onKey}
      className={cn('relative flex min-h-0 flex-col bg-background text-foreground outline-none', p.className)}
      data-disasm=""
      aria-label="Disassembly"
    >
      <div className="flex shrink-0 flex-wrap items-center gap-1 border-b border-border-subtle px-2 py-1.5">
        {narrow && (
          <Button variant="ghost" size="sm" className="h-7 px-2 text-xs" aria-expanded={sideOpen} onClick={() => setSideOpen((v) => !v)}>
            <ListTree className="size-3.5" />
            Symbols
          </Button>
        )}
        <div role="tablist" aria-label="View" className="flex items-center gap-0.5 rounded-lg bg-layer-2 p-0.5">
          {TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              className={cn('h-6 rounded-md px-2 text-xs text-fg-secondary', tab === t.id && 'bg-background text-foreground shadow-sm')}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>
        <div className="flex-1" />
        {p.setArch && (
          <Select label="Slice" value={p.arch ?? ''} options={p.slices} onChange={p.setArch} />
        )}
        {x86 && <Select label="Syntax" value={syntax} options={SYNTAXES} onChange={setSyntax} />}
        {arm32 && <Select label="Mode" value={mode} options={['', 'arm', 'thumb']} names={{ '': 'auto', arm: 'arm', thumb: 'thumb' }} onChange={setMode} />}
        {!x86 && !arm32 && !wasm && <span className="px-1 text-[11px] text-fg-tertiary">{info.arch}</span>}
        {!wasm && (
          <Button variant="ghost" size="sm" className={cn('h-7 px-2 text-xs', bytes && 'bg-layer-2')} aria-pressed={bytes} onClick={() => setBytes((v) => !v)}>
            <Binary className="size-3.5" />
            Bytes
          </Button>
        )}
        <Button variant="ghost" size="sm" className="h-7 px-2 text-xs" aria-label="Go to address or symbol (g)" onClick={() => (setGotoOpen(true), requestAnimationFrame(() => gotoInput.current?.focus()))}>
          <LocateFixed className="size-3.5" />
          Go to
        </Button>
        <Button variant="ghost" size="icon-sm" className="size-7" aria-label="Back (Backspace)" disabled={backs === 0} onClick={back}>
          <ArrowLeft className="size-3.5" />
        </Button>
        <Button variant="ghost" size="icon-sm" className="size-7" aria-label="Reload" onClick={refresh}>
          <RotateCw className="size-3.5" />
        </Button>
      </div>
      {gotoOpen && (
        <form
          className="flex shrink-0 items-center gap-2 border-b border-border-subtle bg-layer-1 px-3 py-1.5"
          onSubmit={(e) => {
            e.preventDefault()
            void submitGoto()
          }}
        >
          <CornerDownRight className="size-3.5 text-fg-tertiary" />
          <input
            ref={gotoInput}
            value={gotoText}
            onChange={(e) => (setGotoText(e.target.value), setGotoErr(null))}
            placeholder="Address (0x1130), symbol, +0x10, or o:0x530 for a file offset"
            aria-label="Go to"
            className="h-7 min-w-0 flex-1 rounded-md border border-border-subtle bg-background px-2 font-mono text-xs outline-none focus:border-ring"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
          />
          {gotoErr && <span className="truncate text-xs text-danger" role="alert">{gotoErr}</span>}
          <Button type="submit" size="sm" variant="outline" className="h-7 text-xs">
            Go
          </Button>
          <Button type="button" variant="ghost" size="icon-sm" className="size-7" aria-label="Close go to (Esc)" onClick={() => (setGotoOpen(false), setGotoErr(null))}>
            <X className="size-3.5" />
          </Button>
        </form>
      )}
      <div className="relative flex min-h-0 flex-1">
        {!narrow && <aside className="flex w-64 shrink-0 flex-col border-r border-border-subtle">{sidePane}</aside>}
        {narrow && sideOpen && <aside className="absolute inset-y-0 left-0 z-20 flex w-[min(20rem,85%)] flex-col border-r border-border-subtle bg-background shadow-lg">{sidePane}</aside>}
        <main className="flex min-w-0 flex-1 flex-col">
          {tab === 'listing' &&
            (wasm ? (
              <WatPane q={wat} />
            ) : (
              <ListingPane
                listing={listing}
                lines={lines}
                st={st}
                selIndex={selIndex}
                bytes={bytes && !narrow ? true : bytes && narrow ? false : false}
                onSelect={(addr) => st.section && setSel({ section: st.section, addr })}
                onFollow={follow}
                onHex={(row) => {
                  const o = big(row.offset)
                  if (o === null) return
                  setHexFocus(Number(o))
                  setHexMark([Number(o), Number(o) + row.bytes.length / 2])
                  setTab('hex')
                }}
                loadError={st.error}
              />
            ))}
          {tab === 'graph' &&
            (wasm ? (
              <Note>wasm control flow is structured (block / loop / if); read it in the Listing.</Note>
            ) : cfgQ.error ? (
              <Note danger>{errText(cfgQ.error)}</Note>
            ) : !cfgQ.data ? (
              <Note>{sel ? 'Building the control-flow graph…' : 'Select an instruction to graph its function.'}</Note>
            ) : (
              <GraphPane
                g={cfgQ.data}
                selected={sel?.addr ?? null}
                onSelect={(addr) => sel && setSel({ section: sel.section, addr })}
                onOpen={(addr) => {
                  if (!sel) return
                  show({ section: sel.section, addr }, null)
                  setTab('listing')
                }}
                onFollow={follow}
              />
            ))}
          {tab === 'hex' && <HexPane scope={scope} client={client} focus={hexFocus ?? (selRow?.offset ? Number(big(selRow.offset)) : null)} mark={hexMark ?? (selRow?.offset ? [Number(big(selRow.offset)), Number(big(selRow.offset)) + selRow.bytes.length / 2] : null)} />}
          {tab === 'strings' && (
            <StringsPane
              scope={scope}
              client={client}
              onOpen={(r) => {
                const o = big(r.offset)
                if (o === null) return
                setHexFocus(Number(o))
                setHexMark([Number(o), Number(o) + r.text.length * (r.encoding === 'utf16le' ? 2 : 1)])
                setTab('hex')
              }}
            />
          )}
          {tab === 'info' && <InfoPane info={info} />}
        </main>
      </div>
      <div className="flex shrink-0 items-center gap-3 border-t border-border-subtle px-3 py-1 text-[11px] text-fg-secondary" data-disasm-status="">
        <span className="shrink-0 font-medium text-foreground">
          {info.container} · {info.arch}
          {info.kind ? ` · ${info.kind}` : ''}
        </span>
        {loc && <span className="truncate font-mono">{loc}</span>}
        {!wasm && tab === 'listing' && st.warning && <span className="truncate text-warning" title={st.warning}>linear sweep: data in code decodes as instructions</span>}
        {!wasm && tab === 'listing' && st.note && <span className="truncate text-fg-tertiary" title={st.note}>{st.note}</span>}
        {status && (
          <span className="truncate text-danger" role="status">
            {status}
          </span>
        )}
        <span className="ml-auto shrink-0 text-fg-tertiary">{st.loading ? 'loading…' : fns && !wasm && fns.all.length === 0 && fnQ.data?.note ? 'stripped: starts at the entry point' : ''}</span>
      </div>
    </div>
  )
}

/** `section · 0x1130 · off 0x530 · classify+0x2`. */
function describe(sel: Loc, sections: readonly Sect[], fn: string | undefined, row: DisasmRow | null): string {
  const s = sections.find((x) => x.name === sel.section)
  const a = big(sel.addr) ?? 0n
  const off = row?.offset ?? (s?.offset != null ? hex(s.offset + (a - s.addr)) : null)
  return [sel.section, sel.addr, off ? `off ${off}` : null, fn ?? null].filter(Boolean).join(' · ')
}

function Note({ children, danger }: { children: ReactNode; danger?: boolean }) {
  return <p className={cn('m-4 text-sm', danger ? 'rounded-lg bg-danger-bg px-3 py-2 font-mono text-xs text-danger wrap-anywhere' : 'text-fg-secondary')}>{children}</p>
}

function Select({ label, value, options, names, onChange }: { label: string; value: string; options: string[]; names?: Record<string, string>; onChange(v: string): void }) {
  return (
    <label className="flex items-center gap-1 text-[11px] text-fg-tertiary">
      {label}
      <select
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className="h-7 rounded-md border border-border-subtle bg-layer-1 px-1.5 text-xs text-foreground outline-none focus:border-ring"
      >
        {options.map((o) => (
          <option key={o} value={o}>
            {names?.[o] ?? o}
          </option>
        ))}
      </select>
    </label>
  )
}

function ListingPane({
  listing,
  lines,
  st,
  selIndex,
  bytes,
  onSelect,
  onFollow,
  onHex,
  loadError,
}: {
  listing: Listing | null
  lines: Line[]
  st: ListingState
  selIndex: number
  bytes: boolean
  onSelect(addr: string): void
  onFollow(row: DisasmRow): void
  onHex(row: DisasmRow): void
  loadError: BinaryError | null
}) {
  const box = useRef<HTMLDivElement>(null)
  const v = useVirtualizer({ count: lines.length, getScrollElement: () => box.current, estimateSize: () => ROW, overscan: 30, initialRect: { width: 1000, height: 640 } })
  // Keep the rows on screen where they were when a backward page lands above them.
  const firstKey = useRef<string | null>(null)
  useLayoutEffect(() => {
    const prev = firstKey.current
    firstKey.current = lines[0]?.key ?? null
    const el = box.current
    if (!el || !prev || prev === lines[0]?.key) return
    const at = lines.findIndex((l) => l.key === prev)
    if (at > 0) el.scrollTop += at * ROW
  }, [lines])
  // The selection on screen (a jump, the arrows); centred only when it is off screen.
  useEffect(() => {
    if (selIndex < 0) return
    const el = box.current
    const top = selIndex * ROW
    if (el && top >= el.scrollTop && top + ROW <= el.scrollTop + el.clientHeight) return
    v.scrollToIndex(selIndex, { align: 'center' })
  }, [v, selIndex])
  const onScroll = () => {
    const el = box.current
    if (!el || !listing) return
    if (el.scrollTop + el.clientHeight > el.scrollHeight - 30 * ROW) void listing.forward()
    if (el.scrollTop < 10 * ROW) void listing.backward()
  }
  // A page that does not fill the box (or a resync that ended one early) never scrolls: grow until it does.
  useEffect(() => {
    const el = box.current
    if (!el || !listing || st.loading || st.error) return
    if (!st.atEnd && el.scrollHeight - el.scrollTop - el.clientHeight < 30 * ROW) void listing.forward()
  }, [listing, lines.length, st.loading, st.atEnd, st.error])
  if (st.error && !lines.length) {
    return (
      <Note danger>
        {errText(st.error)}
        {st.error.kind === 'unsupported' ? ' The Hex tab still reads the bytes.' : ''}
      </Note>
    )
  }
  if (!lines.length) return <Note>{st.loading ? 'Disassembling…' : 'Nothing to show.'}</Note>
  const addrW = Math.max(8, ...lines.slice(0, 1).concat(lines.slice(-1)).map((l) => (l.kind === 'insn' ? l.row.addr : l.addr).length - 2))
  // Operands as wide as the longest loaded (24–64ch) so the comments line up after them, as in objdump.
  const opsW = Math.min(64, Math.max(24, ...lines.map((l) => (l.kind === 'insn' ? splitInsn(l.row.text)[1].length + 1 : 0))))
  const cols = `${addrW + 1}ch ${bytes ? '25ch ' : ''}9ch ${opsW}ch minmax(0, 1fr)`
  return (
    <div ref={box} onScroll={onScroll} className="min-h-0 flex-1 overflow-auto font-mono text-xs leading-5" data-disasm-listing="">
      {!st.atStart && st.loading === 'backward' && <div className="sticky top-0 z-10 bg-layer-1 px-3 text-[11px] text-fg-tertiary">loading earlier…</div>}
      <div className="relative min-w-max" style={{ height: v.getTotalSize() }}>
        {v.getVirtualItems().map((it) => {
          const l = lines[it.index]!
          if (l.kind === 'label') {
            return (
              <div key={it.key} className="absolute left-0 flex h-5 w-full items-end gap-2 border-t border-border-subtle px-3 font-semibold text-fg-accent" style={{ top: it.start }} data-label={l.addr}>
                <span className="text-fg-tertiary font-normal">{l.addr.slice(2).padStart(addrW, '0')}</span>
                <span className="truncate">{l.names.join(', ')}:</span>
              </div>
            )
          }
          const r = l.row
          const [mn, ops] = splitInsn(r.text)
          const sel = it.index === selIndex
          return (
            <div
              key={it.key}
              data-addr={r.addr}
              aria-selected={sel}
              className={cn('absolute left-0 grid h-5 w-full cursor-default items-center gap-x-2 px-3 whitespace-pre', sel ? 'bg-fg-accent/12 shadow-[inset_2px_0_0_0_var(--color-fg-accent)]' : 'hover:bg-layer-1', r.invalid && 'text-fg-tertiary')}
              style={{ top: it.start, gridTemplateColumns: cols }}
              onClick={() => onSelect(r.addr)}
              onDoubleClick={() => (r.target ? onFollow(r) : onHex(r))}
            >
              <span className="text-fg-tertiary tabular-nums">{r.addr.slice(2).padStart(addrW, '0')}</span>
              {bytes && <span className="truncate text-fg-tertiary">{spacedBytes(r.bytes)}</span>}
              <span className={cn('font-medium', flowTone(r.flow))}>{mn}</span>
              {r.target ? (
                <button type="button" className="truncate text-left underline decoration-dotted underline-offset-2 hover:text-fg-accent" onClick={(e) => (e.stopPropagation(), onSelect(r.addr), onFollow(r))} title={`Go to ${r.target}`}>
                  {ops}
                </button>
              ) : (
                <span className="truncate">{ops}</span>
              )}
              {r.note ? (
                r.target ? (
                  <button type="button" className="truncate text-left text-fg-accent hover:underline" onClick={(e) => (e.stopPropagation(), onSelect(r.addr), onFollow(r))}>
                    ; {r.note}
                  </button>
                ) : (
                  <span className="truncate text-fg-secondary">; {r.note}</span>
                )
              ) : (
                <span />
              )}
            </div>
          )
        })}
      </div>
      {st.atEnd && <div className="px-3 py-1 text-[11px] text-fg-tertiary">end of {st.section}</div>}
      {loadError && lines.length > 0 && <div className="px-3 py-1 text-[11px] text-danger">{errText(loadError)}</div>}
    </div>
  )
}

/** wasm: the selected function as WAT (`(;@offset;)` per instruction), lines virtualised. */
function WatPane({ q }: { q: WatResult }) {
  const box = useRef<HTMLDivElement>(null)
  const lines = useMemo(() => (q.data?.listing ?? '').split('\n'), [q.data])
  const v = useVirtualizer({ count: lines.length, getScrollElement: () => box.current, estimateSize: () => ROW, overscan: 30, initialRect: { width: 1000, height: 640 } })
  if (q.error) return <Note danger>{errText(q.error)}</Note>
  if (!q.data) return <Note>Select a function.</Note>
  return (
    <div ref={box} className="min-h-0 flex-1 overflow-auto font-mono text-xs leading-5" data-disasm-wat="">
      <div className="relative min-w-max" style={{ height: v.getTotalSize() }}>
        {v.getVirtualItems().map((it) => {
          const text = lines[it.index]!
          const m = /^(\s*)(\(;@[0-9a-f]+\s*;\))?(.*)$/.exec(text)
          return (
            <div key={it.key} className="absolute left-0 h-5 w-full px-3 whitespace-pre" style={{ top: it.start }}>
              {m?.[1]}
              {m?.[2] && <span className="text-fg-tertiary">{m[2]}</span>}
              <span className={/^\s*(call|br|br_if|br_table|return|unreachable)\b/.test(m?.[3] ?? '') ? flowTone(/call/.test(m?.[3] ?? '') ? 'call' : /return|unreachable/.test(m?.[3] ?? '') ? 'return' : 'jump') : ''}>{m?.[3]}</span>
            </div>
          )
        })}
      </div>
      {q.data.truncated && <div className="px-3 py-1 text-[11px] text-warning">listing truncated by the engine</div>}
    </div>
  )
}

function SidePane(p: {
  scope: string
  client: BinaryClient
  info: Inspect
  side: Side
  setSide(s: Side): void
  query: string
  setQuery(q: string): void
  inputRef: React.RefObject<HTMLInputElement | null>
  functions: FunctionsResult
  allSymbols: boolean
  setAllSymbols?: (v: boolean) => void
  sectionsRows: SectionRow[] | undefined
  current: string | null
  onFunction(r: FunctionRow): void
  onSection(r: SectionRow): void
  onAddress(addr: string): void
}) {
  const [debounced, setDebounced] = useState(p.query)
  useEffect(() => {
    const t = setTimeout(() => setDebounced(p.query), 250)
    return () => clearTimeout(t)
  }, [p.query])
  const pe = p.info.container === 'pe'
  const imageBase = big(typeof p.info.image_base === 'string' ? p.info.image_base : null) ?? 0n
  const truncated = p.functions.data?.truncated ?? false
  // A truncated list searches the engine (`pattern`); a complete one filters here.
  const server = useFunctions(p.scope, p.client, truncated && debounced !== '', p.allSymbols, debounced ? literal(debounced) : '')
  const imports = useNamed(p.scope, p.client, 'imports', p.side === 'imports')
  const exports = useNamed(p.scope, p.client, 'exports', p.side === 'exports')
  const q = p.query.trim().toLowerCase()
  type Item = { key: string; name: string; sub: string; aux?: string; on?: () => void; active?: boolean }
  const items = useMemo((): { list: Item[]; total: number; loading: boolean; error: unknown } => {
    const match = (...xs: (string | undefined)[]) => !q || xs.some((x) => x?.toLowerCase().includes(q))
    if (p.side === 'functions') {
      const src = truncated && debounced ? server : p.functions
      const rows = src.data?.rows ?? []
      return {
        list: rows
          .filter((r) => match(r.name, r.raw_name, r.addr, r.index))
          .map((r) => ({
            key: `${r.section ?? ''}${r.addr ?? r.index}${r.raw_name ?? r.name}`,
            name: r.name || (r.index !== undefined ? `func[${r.index}]` : '?'),
            sub: r.addr ?? (r.index !== undefined ? `#${r.index}` : ''),
            aux: r.kind === 'import' ? 'import' : r.kind !== 'function' && r.kind !== 'defined' ? r.kind : r.size && r.size !== '0' ? `${r.size} B` : undefined,
            on: r.kind === 'import' ? undefined : () => p.onFunction(r),
            active: p.current !== null && (r.name === p.current || r.index === p.current),
          })),
        total: src.data?.total ?? 0,
        loading: src.isPending && src.fetchStatus !== 'idle',
        error: src.error,
      }
    }
    if (p.side === 'sections') {
      const rows = p.sectionsRows ?? []
      return {
        list: rows.filter((r) => match(r.name, r.kind, r.addr)).map((r) => ({ key: `${r.name}${r.offset}`, name: r.name, sub: r.addr || r.offset, aux: `${r.kind} · ${r.size} B`, on: () => p.onSection(r) })),
        total: rows.length,
        loading: !p.sectionsRows,
        error: null,
      }
    }
    const src = p.side === 'imports' ? imports : exports
    const rows = src.data?.rows ?? []
    const list = rows
      .filter((r) => match(...Object.values(r)))
      .map((r: NamedRow, i): Item => {
        const name = r.name ?? r.raw_name ?? '?'
        if (p.side === 'imports') {
          const lib = r.library ?? r.dll ?? r.module ?? ''
          const slot = r.iat_slot
          return { key: `${i}`, name, sub: lib, aux: slot, on: slot ? () => p.onAddress(slot) : undefined }
        }
        const addr = r.addr ?? (r.rva ? hex(imageBase + (big(r.rva) ?? 0n)) : undefined)
        return { key: `${i}`, name, sub: addr ?? r.kind ?? '', aux: r.forwarded || undefined, on: addr && /^0x/.test(addr) && !pe ? () => p.onAddress(addr) : addr && pe ? () => p.onAddress(addr) : undefined }
      })
    return { list, total: src.data?.total ?? 0, loading: src.isPending && src.fetchStatus !== 'idle', error: src.error }
  }, [p, q, truncated, debounced, server, imports, exports, imageBase, pe])

  const box = useRef<HTMLDivElement>(null)
  const v = useVirtualizer({ count: items.list.length, getScrollElement: () => box.current, estimateSize: () => 40, overscan: 12, initialRect: { width: 256, height: 640 } })
  return (
    <>
      <div className="flex shrink-0 flex-wrap gap-0.5 border-b border-border-subtle p-1.5" role="tablist" aria-label="Lists">
        {SIDES.map((s) => (
          <button
            key={s.id}
            type="button"
            role="tab"
            aria-selected={p.side === s.id}
            className={cn('h-6 rounded-md px-1.5 text-[11px] text-fg-secondary', p.side === s.id && 'bg-layer-2 text-foreground')}
            onClick={() => p.setSide(s.id)}
          >
            {s.label}
          </button>
        ))}
      </div>
      <div className="flex shrink-0 items-center gap-1.5 border-b border-border-subtle px-2 py-1.5">
        <Search className="size-3.5 shrink-0 text-fg-tertiary" />
        <input
          ref={p.inputRef}
          value={p.query}
          onChange={(e) => p.setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              e.stopPropagation()
              ;(e.target as HTMLInputElement).blur()
            }
            if (e.key === 'Enter') items.list[0]?.on?.()
          }}
          placeholder={`Search ${p.side} (/)`}
          aria-label={`Search ${p.side}`}
          className="h-6 min-w-0 flex-1 bg-transparent text-xs outline-none placeholder:text-fg-tertiary"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
        />
      </div>
      {p.side === 'functions' && p.setAllSymbols && (
        <label className="flex shrink-0 items-center gap-1.5 border-b border-border-subtle px-2 py-1 text-[11px] text-fg-secondary">
          <input type="checkbox" checked={p.allSymbols} onChange={(e) => p.setAllSymbols?.(e.target.checked)} />
          Data symbols too
        </label>
      )}
      <div ref={box} className="min-h-0 flex-1 overflow-auto" data-disasm-side={p.side}>
        {items.error ? (
          <p className="p-3 font-mono text-[11px] text-danger wrap-anywhere">{errText(items.error)}</p>
        ) : items.loading ? (
          <p className="p-3 text-xs text-fg-tertiary">Loading…</p>
        ) : !items.list.length ? (
          <p className="p-3 text-xs text-fg-tertiary">{p.side === 'functions' && p.functions.data?.note ? p.functions.data.note : `No ${p.side}${q ? ' match' : ''}.`}</p>
        ) : (
          <div className="relative" style={{ height: v.getTotalSize() }}>
            {v.getVirtualItems().map((it) => {
              const r = items.list[it.index]!
              return (
                <button
                  key={it.key}
                  type="button"
                  disabled={!r.on}
                  onClick={r.on}
                  className={cn('absolute left-0 flex h-10 w-full min-w-0 flex-col justify-center px-2.5 text-left disabled:cursor-default', r.active ? 'bg-fg-accent/12' : 'enabled:hover:bg-layer-1')}
                  style={{ top: it.start }}
                  data-name={r.name}
                >
                  <span className={cn('w-full truncate font-mono text-xs leading-[18px]', r.active && 'text-fg-accent')}>{r.name}</span>
                  <span className="flex w-full gap-2 font-mono text-[10px] leading-[14px] text-fg-tertiary">
                    <span className="truncate">{r.sub}</span>
                    {r.aux && <span className="ml-auto shrink-0">{r.aux}</span>}
                  </span>
                </button>
              )
            })}
          </div>
        )}
      </div>
      <div className="shrink-0 border-t border-border-subtle px-2 py-1 text-[10px] text-fg-tertiary">
        {items.list.length} shown{items.total > items.list.length ? ` of ${items.total}` : ''}
        {p.side === 'functions' && truncated && !debounced ? ` · first ${SIDE_ROWS}; search to reach the rest` : ''}
      </div>
    </>
  )
}

function StringsPane({ scope, client, onOpen }: { scope: string; client: BinaryClient; onOpen(r: StringRow): void }) {
  const [text, setText] = useState('')
  const [pattern, setPattern] = useState('')
  useEffect(() => {
    const t = setTimeout(() => setPattern(text ? literal(text) : ''), 250)
    return () => clearTimeout(t)
  }, [text])
  const q = useStrings(scope, client, true, pattern)
  const rows = q.data?.rows ?? []
  const box = useRef<HTMLDivElement>(null)
  const [sel, setSel] = useState(-1)
  const v = useVirtualizer({ count: rows.length, getScrollElement: () => box.current, estimateSize: () => ROW, overscan: 30, initialRect: { width: 1000, height: 640 } })
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-border-subtle px-3 py-1.5">
        <Search className="size-3.5 text-fg-tertiary" />
        <input
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder="Filter strings"
          aria-label="Filter strings"
          className="h-6 min-w-0 flex-1 bg-transparent text-xs outline-none placeholder:text-fg-tertiary"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
        />
        <span className="shrink-0 text-[11px] text-fg-tertiary">
          {q.data ? `${rows.length}${q.data.total > rows.length ? ` of ${q.data.total}` : ''}${q.data.capped_at ? ` (scan capped at ${q.data.capped_at})` : ''}` : ''}
        </span>
      </div>
      {q.error ? (
        <Note danger>{errText(q.error)}</Note>
      ) : !q.data ? (
        <Note>Scanning…</Note>
      ) : (
        <div ref={box} className="min-h-0 flex-1 overflow-auto font-mono text-xs leading-5" data-disasm-strings="">
          <div className="relative min-w-max" style={{ height: v.getTotalSize() }}>
            {v.getVirtualItems().map((it) => {
              const r = rows[it.index]!
              return (
                <div
                  key={it.key}
                  className={cn('absolute left-0 grid h-5 w-full cursor-default gap-x-3 px-3 whitespace-pre', it.index === sel ? 'bg-fg-accent/12' : 'hover:bg-layer-1')}
                  style={{ top: it.start, gridTemplateColumns: '10ch 12ch 10ch 4ch minmax(0, 1fr)' }}
                  onClick={() => setSel(it.index)}
                  onDoubleClick={() => onOpen(r)}
                >
                  <button type="button" className="text-left text-fg-accent tabular-nums hover:underline" onClick={() => onOpen(r)} title="Show in Hex">
                    {r.offset}
                  </button>
                  <span className="truncate text-fg-tertiary">{r.addr}</span>
                  <span className="truncate text-fg-secondary">{r.section}</span>
                  <span className="text-fg-tertiary">{r.encoding === 'utf16le' ? 'u16' : 'a'}</span>
                  <span className="truncate">{r.text}</span>
                </div>
              )
            })}
          </div>
        </div>
      )}
      {q.data && q.data.total > STRING_ROWS && <div className="shrink-0 border-t border-border-subtle px-3 py-1 text-[11px] text-fg-tertiary">first {STRING_ROWS}; filter to reach the rest</div>}
    </div>
  )
}

/** `file_inspect`'s header: scalars as rows, lists and objects as compact JSON. */
function InfoPane({ info }: { info: Inspect }) {
  const entries = Object.entries(info).filter(([k]) => k !== 'sections')
  return (
    <div className="min-h-0 flex-1 overflow-auto p-4" data-disasm-info="">
      <dl className="grid grid-cols-[minmax(8rem,max-content)_1fr] gap-x-4 gap-y-1.5 text-xs">
        {entries.map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="text-fg-secondary">{k.replace(/_/g, ' ')}</dt>
            <dd className="min-w-0 font-mono wrap-anywhere">
              {v === null || v === undefined ? (
                <span className="text-fg-tertiary">—</span>
              ) : typeof v === 'object' ? (
                <pre className="max-h-48 overflow-auto rounded-md bg-layer-1 p-2 text-[11px] whitespace-pre-wrap">{JSON.stringify(v, null, 1)}</pre>
              ) : (
                String(v)
              )}
            </dd>
          </div>
        ))}
      </dl>
      {info.sections && info.sections.length > 0 && (
        <table className="mt-4 w-full text-left font-mono text-[11px]">
          <thead className="text-fg-secondary">
            <tr>
              {['name', 'addr', 'size', 'kind', 'offset', 'entropy'].map((h) => (
                <th key={h} className="border-b border-border-subtle py-1 pr-3 font-normal">
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {info.sections.map((s) => (
              <tr key={`${s.name}${s.offset}`} className="border-b border-border-subtle/60">
                <td className="py-0.5 pr-3">{s.name}</td>
                <td className="pr-3">{s.addr}</td>
                <td className="pr-3">{s.size}</td>
                <td className="pr-3">{s.kind}</td>
                <td className="pr-3">{s.offset}</td>
                <td className="pr-3">{s.entropy?.toFixed(2) ?? ''}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  )
}

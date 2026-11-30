import { useQuerySupport } from '@/rpc/capabilities'
// Owner: U1
import { useQuery } from '@tanstack/react-query'
import { openPath } from '@tauri-apps/plugin-opener'
import { AlertTriangle, Check, ChevronDown, Circle, Copy, Eye, EyeOff, FileText, History, Loader2, Play, Square, X } from 'lucide-react'
import { ThetaGlyph } from '@/components/Mark'
import { createContext, lazy, type ReactNode, Suspense, useContext, useEffect, useRef, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { isApple } from '@/lib/chord'
import { copyText, copyToClipboard } from '@/lib/code-copy'
import { useEngineLabel } from '@/lib/owner'
import { isDesktop, touch } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { disclosureKey, useDisclosure } from '@/lib/tool-runs'
import { cn } from '@/lib/utils'
import type { CellRef } from "@/rpc/bindings/method.cells.output"
import type { CellRun } from "@/rpc/bindings/method.cells.output"
import { useConnection } from '@/store/connection'
import { CodeTokens } from './CodeTokens'
import { setPicked, setStoppedAt, useEdit, usePicked, useStoppedAt } from './edits'
import { AnsiText, CellContainer, CellOutputs, ExecutionCount } from './Outputs'
import { clock, duration, ended, errorText, exitText, refKey, scopeOf } from './store'
import type { CellProps, CellViewState } from './types'
import { OutputDisclosure } from './vendor/nteract/outputs/ansi-output'
import { disarmedReason, gateQuestion, interpreterText, labelOf, RUN_ANYWAY, titleOf } from './view'
// xterm loads with the first live run.
const Terminal = lazy(() => import('@/components/chat/TerminalViewer').then((m) => ({ default: m.Terminal })))

/** `cells.ui_tail_lines` (§8.6, §15.4): the finished view's last lines; the rest is one click away. */
export const TAIL_LINES = 200
/** `cells.kill_after_secs` (W-p): Kill is enabled this long after Stop. */
export const KILL_AFTER_MS = 5000

/**
 * What the host (chat `CellFence`, note `NoteCell`) knows beyond `CellProps`: whether the cell starts unfolded (the
 * latest cell of a reply stays open, §11.1), the `after:` cell's label, the queue position, a refusal or read error
 * to show, a keyboard hint, and `pending` — the fence is still streaming or its reply is not stored yet ("ready when this message is saved", §4.1).
 */
export type CellExtras = {
  open?: boolean
  afterLabel?: string
  queuePos?: number
  notice?: string | null
  hint?: string | null
  pending?: boolean
  // 171:U2-ADD — note hosts: the button's text ("Run Alice's edit"), notice rows of their own (member diff, the code
  // that ran), the interpreter chip as a menu, content under the editor (guest output), a footer item ("ran 14:02").
  runText?: string
  rows?: ReactNode
  chip?: ReactNode
  below?: ReactNode
  footer?: ReactNode
  /** 171F4 N3: the header lines are in the editor (a note): the "#|" pill folds them there, no read-only copy. */
  headerInEditor?: boolean
  /** The host's footer says "ran an earlier version" (a note, 171F4): no stale notice row as well. */
  staleInFooter?: boolean
}
export const CellExtras = createContext<CellExtras>({})

/** DOM id of a cell (the "Replaced by a newer version ↓" link, `?cell=` scroll). */
export const cellDomId = (ref: CellRef) => `cell-${refKey(ref).replace(/[^A-Za-z0-9_-]/g, '_')}`

/** `~/dr-t6/frp-integration/…/sa-frp-integration`: the head and the folder, the middle elided. */
export function middleEllipsis(path: string, max = 44): string {
  if (path.length <= max) return path
  const parts = path.split('/')
  const tail = parts.at(-1) ?? ''
  const head = parts.slice(0, 3).join('/')
  return head.length + tail.length + 2 <= max ? `${head}/…/${tail}` : `…/${tail}`
}

const ordinal = (n: number) => `${n}${n % 10 === 1 && n !== 11 ? 'st' : n % 10 === 2 && n !== 12 ? 'nd' : n % 10 === 3 && n !== 13 ? 'rd' : 'th'}`
const expectText = (run: CellRun) => {
  const met = run.expect.filter((e) => e.met).length
  return met === run.expect.length ? `expect ✓ ${met}/${run.expect.length}` : `expect ✗ ${run.expect.length - met}/${run.expect.length} missed`
}
const succeeded = (run: CellRun) => run.state === 'done'

/** 171F B5: why a run ended without finishing — the record's state, never the exit code (a timeout exits 130 too). */
function stopText(run: CellRun | null): string {
  if (run?.state === 'timeout') return run.secs == null ? 'timed out' : `timed out after ${duration(run.secs)}`
  if (run?.state === 'killed') return 'killed — the kernel was closed; the next run starts fresh'
  return 'stopped by you'
}

/** Seconds since `from`, ticking while `active`. */
function useElapsed(from: number | null, active: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!active) return
    const t = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(t)
  }, [active])
  return from === null ? 0 : Math.max(0, (now - from) / 1000)
}

function StateDot({ view }: { view: CellViewState }) {
  const cls = 'size-3.5 shrink-0'
  switch (view) {
    case 'running':
      return <Loader2 className={cn(cls, 'text-fg-accent motion-safe:animate-spin')} aria-label="running" />
    case 'done':
      return <Check className={cn(cls, 'text-success')} aria-label="done" />
    case 'failed':
      return <X className={cn(cls, 'text-danger')} aria-label="failed" />
    case 'stopped':
      return <Square className={cn(cls, 'fill-current text-fg-secondary')} aria-label="stopped" />
    case 'lost':
    case 'invalid':
      return <AlertTriangle className={cn(cls, 'text-warning')} aria-label={view} />
    default:
      return <Circle className={cn(cls, 'text-fg-tertiary', view === 'queued' && 'text-fg-accent')} aria-label={view} />
  }
}

// 171:U2-ADD exported (Chip, Notice): note cells draw their own rows with the same look.
export function Chip({ children, tone, mono, title }: { children: ReactNode; tone?: 'danger' | 'warning' | 'success' | 'info'; mono?: boolean; title?: string }) {
  return (
    <Badge
      variant="outline"
      title={title}
      className={cn(
        'h-5 max-w-full shrink truncate rounded-md border-border-subtle px-1.5 text-[11px] font-normal text-fg-secondary',
        mono && 'font-mono',
        tone === 'danger' && 'border-danger-border bg-danger-bg text-danger',
        tone === 'warning' && 'border-warning-border bg-warning-bg text-warning',
        tone === 'success' && 'border-success-border bg-success-bg text-success',
        tone === 'info' && 'border-info-border bg-info-bg text-info',
      )}
    >
      {children}
    </Badge>
  )
}

export function Notice({ tone, children }: { tone: 'danger' | 'warning' | 'success' | 'info' | 'muted'; children: ReactNode }) {
  return (
    <div
      className={cn(
        'flex flex-wrap items-center gap-x-2 px-3 py-1.5 text-xs',
        tone === 'danger' && 'bg-danger-bg text-danger',
        tone === 'warning' && 'bg-warning-bg text-warning',
        tone === 'success' && 'bg-success-bg text-success',
        tone === 'info' && 'bg-info-bg text-info',
        tone === 'muted' && 'text-fg-tertiary',
      )}
    >
      {children}
    </div>
  )
}

/**
 * 171F B3: drop the trailing blank rows of a stored screen (newlines with only blanks or SGR codes between them),
 * keeping the SGR codes so a colour still resets: old runs stored a mostly empty 30-row grid.
 */
export const trimBlankTail = (text: string) => text.replace(/(?:\r?\n(?:[ \t]|\x1b\[[0-9;]*m)*)+$/, (tail) => tail.replace(/[\r\n \t]/g, ''))

/**
 * The finished run's text: uses `RunGet.truncated`/`total_lines` (with a fallback for older engines) to offer
 * "Showing last N of M lines — Show all" paging full `out.ansi` via `cell_output`, plus a taller height toggle.
 */
export function StaticText({
  run,
  text,
  at,
  totalLines,
  truncated,
}: {
  run: CellRun
  text: string
  at: string
  totalLines?: number | null
  truncated?: boolean
}) {
  const canQuery1 = useQuerySupport(['cell_output'])
  const api = useApi()
  const [showAll, setShowAll] = useDisclosure(disclosureKey(at, run.id, 'all'))
  const [tall, setTall] = useDisclosure(disclosureKey(at, run.id, 'tall'))
  const trimmed = trimBlankTail(text)
  const lines = trimmed ? trimmed.split('\n') : []
  const serverTruncated =
    truncated === true ||
    (totalLines != null && totalLines > lines.length) ||
    (truncated === undefined &&
      totalLines === undefined &&
      run.output_bytes != null &&
      lines.length >= TAIL_LINES &&
      run.output_bytes > trimmed.length)
  const localTruncated = truncated === undefined && !serverTruncated && lines.length > TAIL_LINES
  const isTruncated = serverTruncated || localTruncated
  const all = useQuery({
    queryKey: ['cells', 'output', run.id, 'all'],
    enabled: canQuery1 && showAll && serverTruncated,
    staleTime: Infinity,
    queryFn: async () => {
      let out = ''
      for (let offset: number | null = 0; offset !== null; ) {
        const page = await api.cell_output(run.id, offset, 256 * 1024, true)
        out += page.text
        offset = page.next
      }
      return trimBlankTail(out)
    },
  })
  const shown =
    showAll && serverTruncated
      ? (all.data ?? trimmed)
      : showAll
        ? trimmed
        : localTruncated
          ? lines.slice(-TAIL_LINES).join('\n')
          : trimmed
  const shownLineCount = localTruncated && !showAll ? TAIL_LINES : lines.length
  const totalCount = totalLines != null && totalLines > shownLineCount ? totalLines : lines.length
  const expanded = showAll || tall
  const canExpandHeight = !isTruncated && lines.length > 30
  return (
    <>
      {isTruncated && !showAll && (
        <div className="flex flex-wrap items-center gap-1.5 pb-1 text-xs text-fg-secondary">
          <span>
            Showing last {shownLineCount.toLocaleString()}
            {totalLines != null || localTruncated ? ` of ${totalCount.toLocaleString()}` : ''} lines
          </span>
          <span aria-hidden>—</span>
          <Button variant="link" size="sm" className="h-6 px-0 text-xs" onClick={() => setShowAll(true)}>
            Show all
          </Button>
        </div>
      )}
      {isTruncated && showAll && (
        <div className="flex flex-wrap items-center gap-1.5 pb-1 text-xs text-fg-secondary">
          <span>{all.isPending ? 'Loading full output…' : `Showing all ${totalCount.toLocaleString()} lines`}</span>
          <span aria-hidden>—</span>
          <Button variant="link" size="sm" className="h-6 px-0 text-xs" onClick={() => setShowAll(false)}>
            Show less
          </Button>
        </div>
      )}
      {canExpandHeight && (
        <div className="flex items-center justify-end pb-1">
          <Button variant="link" size="sm" className="h-5 px-0 text-xs text-fg-secondary" onClick={() => setTall(!tall)}>
            {tall ? 'Show less' : 'Expand height'}
          </Button>
        </div>
      )}
      {all.error && <p className="text-xs text-danger">{errorText(all.error)}</p>}
      <AnsiText
        text={shown}
        className={cn(expanded ? 'max-h-[80vh]' : 'max-h-[40rem]', 'overflow-auto whitespace-pre pl-2 text-xs')}
      />
    </>
  )
}

/** The output of a run that is not live: the record's outputs (`cell_run_get`), shell text as ANSI, rich ones through the media router. */
function RunOutput({ run, at }: { run: CellRun; at: string }) {
  const canQuery2 = useQuerySupport(["cell_run_get"])
  const api = useApi()
  const q = useQuery({ enabled: canQuery2, queryKey: ['cells', 'run', run.id, run.state, run.ended_ms], queryFn: () => api.cell_run_get(run.id), staleTime: Infinity })
  if (q.error) return <p className="text-xs text-danger">{errorText(q.error)}</p>
  if (!q.data) return <p className="text-xs text-fg-tertiary">loading output…</p>
  const outputs = q.data.outputs
  if (outputs.length === 0) return <p className="text-xs text-fg-tertiary">no output</p>
  if (outputs.every((o) => o.output_type === 'stream')) {
    return (
      <StaticText
        run={run}
        text={outputs.map((o) => o.text).join('')}
        at={at}
        totalLines={q.data.total_lines}
        truncated={q.data.truncated}
      />
    )
  }
  return (
    <OutputDisclosure value={disclosureKey(at, run.id)}>
      <CellOutputs run={run.id} outputs={outputs} />
    </OutputDisclosure>
  )
}

/**
 * §7.4: a python run waiting on `input()` / `getpass()`: one line under the output. The answer goes out through
 * `cell_input` as typed, no newline added; a password field is masked; nothing keeps the value once sent.
 */
export function InputLine({ request, onSend }: { request: { prompt: string; password: boolean }; onSend(text: string): void }) {
  const [text, setText] = useState('')
  return (
    <form
      className="flex items-center gap-2 font-mono text-xs"
      onSubmit={(e) => {
        e.preventDefault()
        onSend(text)
        setText('')
      }}
    >
      <label className="flex min-w-0 flex-1 items-center gap-2">
        <span className="shrink-0 text-fg-secondary">{request.prompt || 'input'}</span>
        <input
          type={request.password ? 'password' : 'text'}
          autoComplete="off"
          spellCheck={false}
          value={text}
          onChange={(e) => setText(e.target.value)}
          className="min-w-0 flex-1 rounded-md border border-border bg-background px-2 py-1 pointer-coarse:h-12"
          aria-label={request.prompt || 'Input for the running cell'}
        />
      </label>
      <Button type="submit" size="sm" variant="outline" className="h-7 pointer-coarse:h-12">
        Send
      </Button>
    </form>
  )
}

/** The live shell run: the kernel PTY from mark C (`cell_attach`), typed through `cell_input` (§7.4). */
function LiveTerminal({ run, code, label }: { run: CellRun; code: string; label: string }) {
  const first = code.split('\n').find((l) => l.trim()) ?? ''
  // 183 §4.3: a run on another engine streams there; this header says where instead of promising a live terminal.
  const [elsewhere, setElsewhere] = useState<string | null>(null)
  const where = useEngineLabel(elsewhere ?? '')
  return (
    <div className="flex flex-col gap-1">
      <div className="rounded-md p-0.5 ring-1 ring-fg-accent">
        <p className="truncate px-2 pt-1 font-mono text-xs text-fg-tertiary">$ {first}</p>
        {/* 171F B12: no fixed height — the terminal sizes itself to the rows in use (12 to the 30-row grid), capped at
            60vh. Its parent is a block, not flex: WebKit does not grow a flex item by its own horizontal scrollbar. */}
        <Suspense fallback={null}>
          <Terminal source={{ kind: 'cell', run: run.id }} label={label} onElsewhere={setElsewhere} className="max-h-[60vh]" />
        </Suspense>
      </div>
      <p className="text-xs text-fg-accent">{elsewhere === null ? 'the terminal is live — type or use arrows' : `live output on ${where}`}</p>
    </div>
  )
}

/** 220: copy the cell's code as on screen (the user's edit, else the fence), without its `#|` header (`copyText`). */
function CopyCell({ lang, code }: { lang: string; code: string }) {
  const [done, setDone] = useState(false)
  const copy = async () => {
    if (!(await copyToClipboard(copyText(lang, code)))) return
    setDone(true)
    setTimeout(() => setDone(false), 2000)
  }
  return (
    <Button variant="ghost" size="icon-sm" className="text-fg-tertiary pointer-coarse:min-h-12" aria-label="Copy cell" title="Copy the code (no #| lines)" onClick={() => void copy()}>
      {done ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
    </Button>
  )
}

/** Copy the run's clean text (`cell_output`, no ANSI, §8.6). */
function CopyOutput({ run }: { run: CellRun }) {
  const api = useApi()
  const [done, setDone] = useState(false)
  const copy = async () => {
    let text = ''
    for (let offset: number | null = 0; offset !== null; ) {
      const page = await api.cell_output(run.id, offset, 256 * 1024, false)
      text += page.text
      offset = page.next
    }
    await navigator.clipboard.writeText(text)
    setDone(true)
    setTimeout(() => setDone(false), 2000)
  }
  return (
    <Button variant="ghost" size="sm" className="h-7 gap-1 px-2 text-xs pointer-coarse:h-12" onClick={() => void copy().catch(() => undefined)}>
      {done ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
      copy
    </Button>
  )
}

/** history ▾: this cell's runs (`cell_runs` of its scope, filtered to the cell); picking one shows its output. */
function HistoryMenu({ cellRef, onPick }: { cellRef: CellRef; onPick(run: CellRun): void }) {
  const canQuery3 = useQuerySupport(["cell_runs"])
  const api = useApi()
  const key = refKey(cellRef)
  const [open, setOpen] = useDisclosure(disclosureKey(key, 'history'))
  const q = useQuery({ queryKey: ['cells', 'runs', key], queryFn: () => api.cell_runs(scopeOf(cellRef), 50), enabled: canQuery3 && (open) })
  const runs = (q.data ?? []).filter((r) => refKey(r.cell) === key)
  return (
    <DropdownMenu open={open} onOpenChange={setOpen}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" className="h-7 gap-1 px-2 text-xs text-fg-secondary pointer-coarse:h-12">
          <History className="size-3.5" aria-hidden />
          history
          <ChevronDown className="size-3" aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {q.error && <DropdownMenuItem disabled>{errorText(q.error)}</DropdownMenuItem>}
        {q.data && runs.length === 0 && <DropdownMenuItem disabled>no runs yet</DropdownMenuItem>}
        {runs.map((r) => (
          <DropdownMenuItem key={r.id} onSelect={() => onPick(r)} className="font-mono text-xs">
            {clock(r.queued_ms)} · {exitText(r)}
            {r.secs != null && ` · ${duration(r.secs)}`}
            {r.edited && ' · edited'}
            {r.ran_past && ` · ${r.ran_past}`}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** How long an announcement stays in the live region before it is cleared. */
const ANNOUNCE_CLEAR_MS = 5000
let liveRegion: HTMLElement | null = null
let clearing: ReturnType<typeof setTimeout> | undefined
/**
 * §11.9 announcements go through one polite live region, a direct child of `<body>`, never inside a cell (CELLHIST):
 * Radix's modal menus and dialogs (`aria-hidden`'s `hideOthers`) keep every `[aria-live]` node visible, so one inside a
 * note cell made them stamp `aria-hidden` onto ProseMirror's blocks, ProseMirror redrew the cells, and an open
 * `history ▾` re-opened forever. Created empty ahead of the first message (every cell mount ensures it): some screen
 * readers do not speak a region that appears already filled.
 */
export function ensureLiveRegion(): HTMLElement {
  if (!liveRegion?.isConnected) {
    liveRegion = document.createElement('p')
    liveRegion.className = 'sr-only'
    liveRegion.setAttribute('aria-live', 'polite')
    document.body.append(liveRegion)
  }
  return liveRegion
}

/** Empty now, the text on the next frame (so a repeated message is spoken again), cleared after `ANNOUNCE_CLEAR_MS`. */
export function announce(text: string) {
  const region = ensureLiveRegion()
  region.textContent = ''
  clearTimeout(clearing)
  requestAnimationFrame(() => {
    region.textContent = text
    clearTimeout(clearing)
    clearing = setTimeout(() => (region.textContent = ''), ANNOUNCE_CLEAR_MS)
  })
}

/** 171 §11.1: the one cell component for chat, notes and notebooks. */
export function Cell({ cellRef, cell, code, runnable, view, state, latest, host, callbacks, editor, readOnly }: CellProps) {
  const extras = useContext(CellExtras)
  const dataDir = useConnection((s) => s.info?.data_dir)
  const label = labelOf(cell)
  const title = titleOf(cell, cellRef.type === 'chat' ? cellRef.ordinal : undefined)
  const o = cell.options
  const k = refKey(cellRef)
  const picked = usePicked(k)
  const edited = useEdit(k)
  const run = picked ?? latest
  const waiting = latest?.input
  const live = latest?.state === 'running' || latest?.state === 'queued'
  const autoFold = !extras.open && view === 'done' && !picked
  const [outputOpen, setShowOutput] = useDisclosure(disclosureKey(k, 'output'), view !== 'done' || !!extras.open || !!picked)
  const [isFolded, setFolded] = useDisclosure(disclosureKey(k, 'fold'), autoFold)
  const [raw, setRaw] = useDisclosure(disclosureKey(k, 'raw'))
  const [focused, setFocused] = useState(false)
  const stoppedAt = useStoppedAt(latest?.id)
  const elapsed = useElapsed(latest?.started_ms ?? null, latest?.state === 'running')
  const sinceStop = useElapsed(stoppedAt, stoppedAt !== null && live)
  const killReady = stoppedAt !== null && sinceStop * 1000 >= KILL_AFTER_MS

  // §11.9: state changes are announced politely (`announce`); the region exists before the first one.
  useEffect(() => void ensureLiveRegion(), [])
  const seen = useRef(latest ? `${latest.id}:${latest.state}` : '')
  useEffect(() => {
    const now = latest ? `${latest.id}:${latest.state}` : ''
    if (now === seen.current) return
    seen.current = now
    if (!latest) return
    if (latest.state === 'running') announce(`${title} running`)
    else if (ended(latest))
      announce(`${title} finished, ${exitText(latest)}${latest.expect.length ? `, expect ${latest.expect.every((e) => e.met) ? 'met' : 'missed'}` : ''}`)
  }, [latest, title])

  const problems = state?.problems ?? []
  const errors = problems.filter((p) => p.severity === 'error')
  const warnings = problems.filter((p) => p.severity === 'warning')
  const cwdMissing = warnings.find((p) => p.code === 'cwd_not_found')
  // A pending reply shows the button disabled with its reason ("ready when this message is saved"), not no button.
  const canPress = (runnable || !!extras.pending) && !readOnly && view !== 'invalid' && view !== 'superseded' && view !== 'guest'
  // CELLAFTER (§7.6), #1: `after` is advisory — a press of an unarmed cell asks once inline ("preview `x` hasn't run —
  // Run anyway?"); its Run anyway sends the override. Never a dead cell.
  const gate = canPress ? disarmedReason(state, cell) : null
  const [asking, setAsking] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const submittingRef = useRef(false)
  useEffect(() => {
    if (!live) return
    setAsking(false)
    submittingRef.current = false
    setSubmitting(false)
  }, [live])
  const press = (confirmed: boolean) => {
    if (submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setAsking(false)
    const res: unknown = callbacks.onRun({ type: 'cell' }, confirmed)
    if (res && typeof (res as Promise<unknown>).finally === 'function') {
      void (res as Promise<unknown>).finally(() => {
        submittingRef.current = false
        setSubmitting(false)
      })
    } else {
      submittingRef.current = false
      setSubmitting(false)
    }
  }
  const stop = () => {
    if (!latest || !live) return
    if (stoppedAt === null) {
      setStoppedAt(latest.id, Date.now())
      callbacks.onStop(false)
    } else if (killReady) callbacks.onStop(true)
  }

  const mod = isApple() ? '⌘' : 'Ctrl'
  const phoneDanger = touch() && o.danger
  const primary = (() => {
    if (!canPress) return null
    if (live)
      return (
        <div className="flex items-center gap-1">
          <Button size="sm" variant="outline" className="h-7 gap-1 pointer-coarse:h-12" onClick={stop} disabled={stoppedAt !== null} title={`Stop (Ctrl-C) · ${mod}.`}>
            <Square className="size-3 fill-current" aria-hidden />
            Stop
          </Button>
          {latest?.state === 'running' && (
            <Button
              size="sm"
              variant="outline"
              className="h-7 pointer-coarse:h-12"
              disabled={!killReady}
              title="Kill — closes the kernel; the next run starts fresh"
              aria-description={killReady ? undefined : 'Kill is enabled 5 s after Stop'}
              onClick={() => callbacks.onStop(true)}
            >
              Kill
            </Button>
          )}
        </div>
      )
    // A member's edit still names whose text runs (171F `runText` "Run Alice's edit").
    const text = view === 'lost' ? 'Run again' : (extras.runText ?? label) /* 171:U2-ADD */
    const reason = extras.pending ? 'ready when this message is saved' : (gate ?? undefined)
    const disabled = !!extras.pending || !!cwdMissing || submitting
    return (
      <Button
        size="sm"
        variant={o.danger ? 'destructive' : 'default'}
        className={cn('h-7 gap-1 pointer-coarse:h-12 aria-disabled:cursor-not-allowed aria-disabled:opacity-50', phoneDanger && 'w-full')}
        aria-disabled={disabled || undefined}
        aria-description={reason}
        // #1: a long label shows cut with `…`; the whole label is the tooltip.
        title={reason ?? (o.label && o.label !== label ? o.label : undefined)}
        onClick={() => {
          if (disabled || submittingRef.current) return
          if (gate !== null) setAsking(true)
          else press(false)
        }}
      >
        {!o.danger && <Play className="size-3" aria-hidden />}
        {text}
      </Button>
    )
  })()

  const header = (
    <div className="flex flex-wrap items-center gap-1.5 px-3 py-2">
      <StateDot view={view} />
      <span className={cn('mr-1 text-sm font-medium', view === 'superseded' && 'text-fg-tertiary')}>{title}</span>
      {o.danger && <Chip tone="danger">danger</Chip>}
      {extras.chip ?? /* 171:U2-ADD */ <Chip>{interpreterText(cell, state?.interpreter ?? null)}</Chip>}
      {o.cwd && (
        <Chip mono title={o.cwd} tone={cwdMissing ? 'warning' : undefined}>
          {middleEllipsis(o.cwd)}
          {cwdMissing && ' not found'}
        </Chip>
      )}
      {host && <Chip tone="info">on {host.label}</Chip>}
      {o.name && o.label && <Chip mono>{o.name}</Chip>}
      {o.after && (
        <Chip tone={gate ? 'warning' : undefined} title={gate ?? undefined}>
          after: {o.after}
        </Chip>
      )}
      {o.expect.map((e, i) => (
        <Chip key={i} title="expect">
          expect: {e.kind === 'regex' ? `/${e.value}/` : e.value}
        </Chip>
      ))}
      {o.private && <Chip>private</Chip>}
      {(state?.chips ?? []).map((c, i) => (
        <Chip key={`c${i}`} tone={c.stops_run_all ? 'warning' : undefined} title={c.stops_run_all ? 'Run all stops before this cell' : undefined}>
          {c.text}
        </Chip>
      ))}
      {warnings
        .filter((p) => p !== cwdMissing)
        .map((p, i) => (
          <Chip key={`w${i}`} tone="warning" title={p.code}>
            {p.message}
          </Chip>
        ))}
      {view === 'edited' && (
        <Chip>
          <i>edited</i>
        </Chip>
      )}
      {view === 'queued' && <Chip tone="info">queued{extras.queuePos ? ` · ${ordinal(extras.queuePos)}` : ''}</Chip>}
      {latest?.state === 'running' && <span className="font-mono text-xs text-fg-accent tabular-nums">running {duration(elapsed).replace(' s', 's')}</span>}
      <span className="ml-auto flex items-center gap-1">
        {cell.lang === 'python' && run && <ExecutionCount count={null} isExecuting={latest?.state === 'running'} />}
        <CopyCell lang={cell.lang} code={edited ?? code} />
        <Button variant="ghost" size="sm" className="h-7 px-2 text-xs text-fg-tertiary pointer-coarse:h-12" aria-pressed={raw} onClick={() => setRaw(!raw)}>
          #|
        </Button>
        {!phoneDanger && primary}
      </span>
    </div>
  )

  const notices = (
    <>
      {errors.map((p, i) => (
        <Notice key={i} tone="danger">
          {p.message}
        </Notice>
      ))}
      {cwdMissing && <Notice tone="warning">Folder not found — this cell will not start anywhere else. It arms when the folder exists (an earlier cell may create it).</Notice>}
      {state?.superseded_by && (
        <Notice tone="muted">
          <a href={`#${cellDomId(state.superseded_by)}`} className="underline underline-offset-2">
            Replaced by a newer version ↓
          </a>
        </Notice>
      )}
      {state?.member_edit && <Notice tone="warning">Changed by {state.member_edit} since your last run</Notice>}
      {/* 171F4 T2-4: a replaced cell has no Run button; its arming (the newer preview's) is not its own. */}
      {state?.armed && !state.superseded_by && (
        <Notice tone="success">
          {`armed by ${(extras.afterLabel ?? o.after ?? '').toLowerCase()} ✓ ${clock(state.armed.at_ms)} · ${state.armed.summary}`}
        </Notice>
      )}
      {!live && gate && asking && (
        <div className="flex flex-wrap items-center gap-2 border-t border-warning-border bg-warning-bg px-3 py-1.5 text-xs text-warning" role="alert">
          <AlertTriangle className="size-3 shrink-0" aria-hidden />
          <span>{gateQuestion(o.after ?? '', gate)}</span>
          <span className="ml-auto flex items-center gap-1">
            <Button size="sm" variant={o.danger ? 'destructive' : 'outline'} className="h-6 px-2 text-xs pointer-coarse:h-12" disabled={submitting} onClick={() => press(true)}>
              {extras.runText ? `${extras.runText} anyway` : RUN_ANYWAY}
            </Button>
            <Button size="sm" variant="ghost" className="h-6 px-2 text-xs pointer-coarse:h-12" onClick={() => setAsking(false)}>
              Cancel
            </Button>
          </span>
        </div>
      )}
      {view === 'lost' && <Notice tone="warning">lost — engine restarted{latest?.cwd ? ` · ${latest.cwd}` : ''}</Notice>}
      {view === 'stale' && !extras.staleInFooter && <Notice tone="muted">ran an earlier version</Notice>}
      {view === 'edited' && <Notice tone="muted">theuth will see the code that actually ran.</Notice>}
      {view === 'stopped' && <Notice tone="muted">{stopText(latest)}</Notice>}
      {view === 'guest' && <Notice tone="muted">Only the owner can run cells</Notice>}
      {extras.pending && <Notice tone="muted">ready when this message is saved</Notice>}
      {extras.notice && <Notice tone="danger">{extras.notice}</Notice>}
      {extras.hint && <Notice tone="info">{extras.hint}</Notice>}
      {extras.rows /* 171:U2-ADD */}
    </>
  )

  const footer = run && ended(run) && (
    <div className="flex flex-wrap items-center gap-1.5 px-3 py-1.5 text-xs text-fg-secondary">
      <Chip tone={succeeded(run) ? 'success' : run.state === 'failed' ? 'danger' : undefined}>
        {succeeded(run) ? '✓' : '✗'} {exitText(run)}
      </Chip>
      {run.secs != null && <span className="tabular-nums">{duration(run.secs)}</span>}
      {run.expect.length > 0 && <Chip tone={run.expect.every((e) => e.met) ? 'success' : 'danger'}>{expectText(run)}</Chip>}
      {run.edited && <i>edited</i>}
      {picked && <span>run of {clock(picked.queued_ms)}</span>}
      {run.masked > 0 && <span>{run.masked} masked for theuth</span>}
      {extras.footer /* 171:U2-ADD */}
      {run.private && <span>theuth got exit and expect only</span>}
      <span className="ml-auto flex items-center gap-0.5">
        {!readOnly && view !== 'guest' && (
          <Button variant="ghost" size="sm" className="h-7 gap-1 px-2 text-xs pointer-coarse:h-12" onClick={callbacks.onAsk}>
            <ThetaGlyph className="size-3.5" />
            Ask theuth
          </Button>
        )}
        <Button variant="ghost" size="sm" className="h-7 gap-1 px-2 text-xs pointer-coarse:h-12" onClick={() => setShowOutput(!outputOpen)} aria-expanded={outputOpen}>
          {outputOpen ? <EyeOff className="size-3.5" aria-hidden /> : <Eye className="size-3.5" aria-hidden />}
          {outputOpen ? 'hide output' : 'show output'}
        </Button>
        {isDesktop() && dataDir && (
          <Button variant="ghost" size="sm" className="h-7 gap-1 px-2 text-xs pointer-coarse:h-12" onClick={() => void openPath(`${dataDir}/cells/runs/${run.id}`).catch(() => undefined)}>
            <FileText className="size-3.5" aria-hidden />
            Open log
          </Button>
        )}
        <CopyOutput run={run} />
        {!readOnly && <HistoryMenu cellRef={cellRef} onPick={(r) => setPicked(k, r.id === latest?.id ? null : r)} />}
      </span>
    </div>
  )

  const output = live && latest ? (
    latest.state === 'running' && latest.kernel.spec.type === 'shell' ? (
      <LiveTerminal run={latest} code={cell.code} label={label} />
    ) : (
      <div className="flex flex-col gap-1">
        <p className="text-xs text-fg-tertiary">{latest.state === 'queued' ? 'waiting for the kernel…' : 'running…'}</p>
        {waiting && <InputLine request={waiting} onSend={callbacks.onInput} />}
      </div>
    )
  ) : run && ended(run) && outputOpen ? (
    <RunOutput run={run} at={k} />
  ) : null

  const id = cellDomId(cellRef)
  const shell = cn(
    'my-4 overflow-hidden rounded-xl border border-border bg-layer-1',
    o.danger && 'border-[1.5px] border-danger-border',
    view === 'superseded' && 'opacity-60',
  )
  const dataAttrs = { 'data-cell': '', 'data-cell-name': o.name ?? undefined, 'data-cell-ordinal': cellRef.type === 'chat' ? cellRef.ordinal : undefined }

  if (isFolded && run)
    return (
      <div id={id} {...dataAttrs} className={shell}>
        <button
          type="button"
          className="flex w-full flex-wrap items-center gap-2 px-3 py-2 text-left text-sm hover:bg-layer-2 pointer-coarse:min-h-12"
          onClick={() => setFolded(false)}
          aria-expanded={false}
        >
          <StateDot view={view} />
          <span className="font-medium">{title}</span>
          <span className="font-mono text-xs text-fg-secondary">
            {exitText(run)}
            {run.secs != null && ` · ${duration(run.secs)}`}
            {run.expect.length > 0 && ` · ${run.expect.every((e) => e.met) ? 'expect ✓' : 'expect ✗'}`}
          </span>
          {run.summary && <span className="min-w-0 flex-1 truncate text-xs text-fg-tertiary">{run.summary}</span>}
          <span className="ml-auto text-xs text-fg-secondary underline-offset-2 hover:underline">show output</span>
        </button>
      </div>
    )

  return (
    <div
      id={id}
      {...dataAttrs}
      className={shell}
      onFocus={() => setFocused(true)}
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && setFocused(false)}
      onKeyDown={(e) => {
        // §11.7: Mod+. stops; again once Kill is enabled kills.
        if (e.key === '.' && (isApple() ? e.metaKey : e.ctrlKey)) {
          e.preventDefault()
          stop()
        }
      }}
    >
      <CellContainer
        id={refKey(cellRef)}
        cellType="code"
        isFocused={focused}
        // Chat cells have no state lane: the notebook column insets collapse to the card's padding.
        className="[--cell-content-column-inset:0px] sm:[--cell-content-column-inset:0px] [--cell-output-row-inset:0.75rem] sm:[--cell-output-row-inset:0.75rem]"
        isPreviousCellFromFocused
        // 171:U2-ADD — the chrome is `contentEditable={false}` (a no-op in chat): inside a note the cell is a BlockNote
        // node view and only the editor slot (BlockNote's own code content) may take the caret.
        codeContent={
          <>
            <div contentEditable={false}>
              {header}
              {notices}
              {raw && !extras.headerInEditor && (
                <pre className="border-y border-border-subtle px-3 py-1 font-mono text-xs text-fg-tertiary">
                  {/* `#|` lines are comments in bash's grammar whatever the cell's language (js/ts write `//|`). */}
                  <CodeTokens code={cell.header.map((h) => `#| ${h.key}${h.value === null ? '' : `: ${h.value}`}`).join('\n')} lang="bash" />
                </pre>
              )}
            </div>
            <div className={cn('border-t border-border-subtle bg-layer-2/40', view === 'superseded' && 'pointer-events-none')}>{editor}</div>
            <div contentEditable={false}>
              {extras.below}
              {phoneDanger && primary && <div className="p-2">{primary}</div>}
              {footer}
              {!isFolded && autoFold && run && (
                <Button variant="ghost" size="sm" className="mx-2 mb-1 h-7 px-2 text-xs" onClick={() => setFolded(true)}>
                  fold
                </Button>
              )}
            </div>
          </>
        }
        outputContent={output ? <div contentEditable={false}>{output}</div> : undefined}
      />
    </div>
  )
}

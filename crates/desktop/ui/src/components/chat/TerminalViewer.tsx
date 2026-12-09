import { useQuerySupport } from '@/rpc/capabilities'
import '@xterm/xterm/css/xterm.css'
import { FitAddon } from '@xterm/addon-fit'
import { Terminal as Xterm } from '@xterm/xterm'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { AppWindow, Keyboard, X } from 'lucide-react'
import { type ReactNode, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogTitle } from '@/components/ui/dialog'
import { openTerminalsTile } from '@/components/tiles/open'
import { Sheet, SheetClose, SheetContent, SheetTitle } from '@/components/ui/sheet'
import { useIsMobile } from '@/hooks/use-mobile'
import type { PressDragProps } from '@/hooks/use-press-drag'
import { decode, utf8ToB64 } from '@/lib/base64'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { isApple } from '@/lib/chord'
import { runsElsewhere } from '@/lib/front-door'
import { useNeedsTerminalKeys } from '@/lib/mobile'
import { useEngineLabel, useSelfEngine } from '@/lib/owner'
import {
  canPopout,
  findNodeTerminalPopout,
  isPopout,
  onNodeTerminalPopoutChange,
  openPopout,
  popoutLabel,
  popoutOpen,
  takeNodeTerminalPopout,
} from '@/lib/popout'
import { isTauri, onPopoutClosed } from '@/lib/tauri'
import { queryKeys, useApi } from '@/lib/rpc'
import { macKeyBytes } from '@/lib/terminal-keys'
import { swallowEngineQueries } from '@/lib/terminal-replies'
import { tileable } from '@/lib/tiles'
import { cn } from '@/lib/utils'
import type { Api } from '@/rpc/bindings/client'
import type { JobExit } from "@/rpc/bindings/method.agent.output"
import type { Key } from '@/rpc/bindings/method.agent.input'
import type { PtyChunk } from "@/rpc/bindings/method.agent.output"
import type { RunId as CellRunId } from "@/rpc/bindings/method.cells.output"
import type { RpcClient } from '@/rpc/client'
import type { TerminalSummary } from "@/rpc/bindings/method.agent.output"
import { useConnection } from '@/store/connection'
import { useSessionField } from '@/store/sessions'
import { CELL_MIN_ROWS, CELL_ROWS, estimateCellCols } from './cell-size'
import { NodeTerminalPoppedStub } from './PoppedTerminalStub'

export { estimateCellCols, NodeTerminalPoppedStub }

// Fixed soot canvas so the 16-colour palette reads on either app theme.
const BG = '#12100e'
const FG = '#e8dcc8'

/** Full 16-colour xterm theme grounded in the app's dark mineral/ANSI palette (`src/styles.css`), with lifted blacks so ANSI black never disappears on the soot canvas. */
export const XTERM_THEME = {
  background: BG,
  foreground: FG,
  cursor: FG,
  cursorAccent: BG,
  selectionBackground: '#e8dcc855',
  black: '#4a4136',
  red: '#d95038',
  green: '#4f9c7c',
  yellow: '#d99a2b',
  blue: '#6f8fc0',
  magenta: '#b0708f',
  cyan: '#5b8f8a',
  white: '#c9b89a',
  brightBlack: '#8c7e6a',
  brightRed: '#e8735e',
  brightGreen: '#6ec49f',
  brightYellow: '#e5b869',
  brightBlue: '#8eb0e0',
  brightMagenta: '#cc8eab',
  brightCyan: '#7ab8b2',
  brightWhite: '#e8dcc8',
} as const

/**
 * True only when `el` is actually visible to the user (non-zero layout box, document not hidden,
 * not inside an `[inert]` Trellis inactive pane, and not hidden via CSS `visibility: hidden` or
 * `display: none`). Inactive Trellis panes keep non-zero width/height while marked `inert` +
 * `visibility: hidden`, so checking only `clientWidth`/`clientHeight` is insufficient.
 */
export function isVisibleHost(el: HTMLElement | null | undefined): boolean {
  if (!el) return false
  if (el.clientWidth === 0 || el.clientHeight === 0) return false
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return false
  if (typeof el.closest === 'function' && el.closest('[inert]') !== null) return false
  if (typeof getComputedStyle === 'function') {
    try {
      const style = getComputedStyle(el)
      if (style.visibility === 'hidden' || style.visibility === 'collapse' || style.display === 'none') return false
    } catch {
      // ignore non-DOM test doubles
    }
  }
  return true
}
/**
 * Two viewers on one PTY would fight over it, so while a job's popped window is open (its
 * `mark` in the shared localStorage) the panel shows a stub instead of an xterm; the terminal
 * keeps its real current size when any viewer leaves.
 */
/** How long a run of box resizes must pause before the terminal refits (and resizes its PTY). */
const REFIT_MS = 64

/** The rows a cell terminal shows: the rows in use, at least `min`, at most the `grid`. */
export const liveRows = (used: number, min: number, grid: number) => Math.min(grid, Math.max(min, used))

/** Mobile toolbar keys (55 §4.5): what a soft keyboard lacks. The daemon encodes them for the program's modes. */
const TOOLBAR: [string, Key][] = [
  ['Esc', 'escape'],
  ['Tab', 'tab'],
  ['↑', 'up'],
  ['↓', 'down'],
  ['←', 'left'],
  ['→', 'right'],
  ['^C', 'ctrl_c'],
]
/** The cell key row (171 §11.6): raw bytes through `cell_input`, arrows per the program's cursor-key mode. */
export const CELL_KEYS: [string, (app: boolean) => string][] = [
  ['↑', (app) => (app ? '\x1bOA' : '\x1b[A')],
  ['↓', (app) => (app ? '\x1bOB' : '\x1b[B')],
  ['⏎', () => '\r'],
  ['Esc', () => '\x1b'],
  ['Tab', () => '\t'],
  ['^C', () => '\x03'],
]

type JobRef = { session: string; job: string }

/** Where a `Terminal`'s bytes come from: an agent PTY job, a standalone engine login shell (no session/job), or a cell run's kernel PTY (171 §11.1 output). */
export type TerminalSource =
  | { kind: 'pty'; session: string; job: string; engine?: string }
  | { kind: 'shell'; shell: string; engine?: string }
  | { kind: 'cell'; run: CellRunId }

type StreamChunk = PtyChunk | { type: 'disconnected'; reason: string }

/** The trailing `engine` argument of the PTY/shell calls: present only for another engine, so local calls are unchanged. */
const onEngine = (engine?: string): [] | [string] => (engine ? [engine] : [])

/**
 * The wire between one source and an xterm (171 §7.4): bytes stream in (`subscribe_pty` / `subscribe_shell` / `cell_attach`),
 * keystrokes go out one call at a time in typing order (`pty_input` / `shell_input` / `cell_input`), nothing is sent after
 * `exit` or `disconnected`. Hook-free so the test drives it with fakes.
 */
export function attachSource(
  src: TerminalSource,
  term: Pick<Xterm, 'rows' | 'cols' | 'reset' | 'resize' | 'write' | 'onData' | 'attachCustomKeyEventHandler' | 'parser'>,
  api: Pick<Api, 'pty_input' | 'cell_input'> & { shell_input?: Api['shell_input'] },
  client: Pick<RpcClient, 'stream'>,
  onExit: (e: JobExit) => void,
  /** 183 §4.3: the attach was refused `-32014 RunsElsewhere` — the live output stays on `owner`; nothing is attached or sent. */
  onElsewhere?: (owner: string) => void,
  /** Called once a `reset` replay finishes writing, so a live PTY viewer can refit to its current box. */
  onReset?: (rows: number, cols: number) => void,
  /** Called if a standalone shell stream drops or fails to attach. */
  onDisconnect?: (reason: string) => void,
  /** Optional hooks for initial subscribe dims (null when mounted hidden) and suppressing `onResize` echo during reset replay. */
  opts?: {
    initialSize?: { rows: number | null; cols: number | null }
    onResetResize?: (applying: boolean) => void
  },
) {
  let ended = false
  let lane: Promise<unknown> = Promise.resolve()
  const call =
    src.kind === 'pty'
      ? (d: string) => api.pty_input(src.session, src.job, d, null, ...onEngine(src.engine))
      : src.kind === 'shell'
        ? (d: string) => api.shell_input!(src.shell, d, null, ...onEngine(src.engine))
        : (d: string) => api.cell_input(src.run, utf8ToB64(d))
  const send = (d: string) => {
    if (ended) return
    lane = lane.then(() => call(d).catch(() => undefined))
  }
  const input = term.onData(send)
  // 167 D1: macOS editing keys as Terminal.app sends them, through the same lane.
  const mac = isApple()
  term.attachCustomKeyEventHandler((e) => {
    const d = macKeyBytes(e, mac)
    if (d === null) return true
    e.preventDefault()
    send(d)
    return false
  })
  // 167 D2: the engine is the one responder for the queries it answers; this xterm keeps the rest.
  swallowEngineQueries(term.parser)
  const chunk = (c: StreamChunk) => {
    switch (c.type) {
      case 'reset':
        term.reset()
        if (term.rows !== c.rows || term.cols !== c.cols) {
          opts?.onResetResize?.(true)
          try {
            term.resize(c.cols, c.rows)
          } finally {
            opts?.onResetResize?.(false)
          }
        }
        if (onReset) term.write(decode(c.data), () => onReset(c.rows, c.cols))
        else term.write(decode(c.data))
        break
      case 'data':
        term.write(decode(c.data))
        break
      case 'exit':
        // Once: a reconnect replays the stream, exit included.
        if (ended) break
        ended = true
        onExit(c.exit)
        break
      case 'disconnected':
        if (ended) break
        ended = true
        onDisconnect?.(c.reason)
        break
    }
  }
  const initRows = opts?.initialSize ? opts.initialSize.rows : term.rows
  const initCols = opts?.initialSize ? opts.initialSize.cols : term.cols
  const off = (
    src.kind === 'pty'
      ? client.stream<PtyChunk>('subscribe_pty', [src.session, src.job, initRows, initCols, ...onEngine(src.engine)], 'unsubscribe_pty', chunk)
      : src.kind === 'shell'
        ? client.stream<StreamChunk>('subscribe_shell', [src.shell, initRows, initCols, ...onEngine(src.engine)], 'unsubscribe_shell', chunk)
        : client.stream<PtyChunk>('cell_attach', [src.run, term.rows, term.cols], 'cell_detach', chunk)
  ).catch((e: unknown) => {
    const r = runsElsewhere(e)
    if (r) {
      ended = true
      onElsewhere?.(r.owner)
      return async () => {}
    }
    if (src.kind === 'shell' && onDisconnect) {
      ended = true
      onDisconnect(e instanceof Error ? e.message : String(e))
      return async () => {}
    }
    throw e
  })
  return {
    send,
    ended: () => ended,
    dispose() {
      void off.then((f) => f())
      input.dispose()
    },
  }
}

const exitText = (e: JobExit) => (typeof e === 'string' ? e : `exit ${e.exited}`)

const labelOf = (t: TerminalSummary | undefined, job: JobRef) => (t ? `${t.name ?? t.command} · ${t.state}` : job.job)

/** `list_terminals(session, descendants)`, polled while mounted: the selector's rows and each job's name/state. */
const terminalsQuery = (api: Api, session: string) => ({
  queryKey: queryKeys.terminals(session),
  queryFn: () => api.list_terminals(session, true),
  staleTime: 0,
  refetchInterval: 5000,
  refetchIntervalInBackground: false,
})

// The mark a popped window leaves for the panel in the other window (`storage` events cross windows, like `composer-drafts`).
const mark = (j: JobRef) => `pty-popout:${j.session}/${j.job}`
const marked = (j: JobRef) => {
  try {
    return typeof localStorage !== 'undefined' && localStorage.getItem(mark(j)) !== null
  } catch {
    return false
  }
}
const markListeners = new Set<() => void>()
const notifyMarks = () => {
  for (const fn of markListeners) fn()
}
export function setPopoutMark(j: JobRef): void {
  try {
    localStorage.setItem(mark(j), '1')
  } catch {
    // ignore storage errors
  }
  notifyMarks()
}
export function clearPopoutMark(j: JobRef): void {
  try {
    localStorage.removeItem(mark(j))
  } catch {
    // ignore storage errors
  }
  notifyMarks()
}
const subscribeMarks = (cb: () => void) => {
  markListeners.add(cb)
  const offNode = onNodeTerminalPopoutChange(cb)
  if (typeof window !== 'undefined') window.addEventListener('storage', cb)
  return () => {
    markListeners.delete(cb)
    offNode()
    if (typeof window !== 'undefined') window.removeEventListener('storage', cb)
  }
}
/**
 * Whether `job` is showing in its own window right now (the panel then defers to it).
 * In Tauri, verifies against the live window list (`popoutOpen`) and clears stale `localStorage` marks
 * (e.g. when a popout window closed natively without firing `pagehide`) or on `popout-closed`.
 */
export function usePoppedElsewhere(job: JobRef | null): boolean {
  const isMarked = useSyncExternalStore(subscribeMarks, () => job !== null && marked(job), () => false)
  const session = job?.session ?? null
  const jobId = job?.job ?? null
  useEffect(() => {
    if (!session || !jobId || !isTauri()) return
    const ref: JobRef = { session, job: jobId }
    const target = { kind: 'pty', session, job: jobId } as const
    const label = popoutLabel(target)
    let cancelled = false
    const verify = () => {
      if (!marked(ref)) return
      void popoutOpen(target).then((open) => {
        if (!cancelled && !open) clearPopoutMark(ref)
      })
    }
    if (isMarked) verify()
    window.addEventListener('focus', verify)
    const off = onPopoutClosed((closed) => {
      if (closed === label) clearPopoutMark(ref)
    })
    return () => {
      cancelled = true
      window.removeEventListener('focus', verify)
      void off.then((u) => u())
    }
  }, [session, jobId, isMarked])
  return isMarked
}

/**
 * Whether an owner/node terminal (`shell` on optional `engine`) is already open in its own
 * `node-terminal` popout window. When true, an inline `show_pty` tile must render a stub
 * instead of mounting a competing `<Terminal>` that would steal focus and resize the owner's window.
 */
export function useNodeTerminalPoppedElsewhere(
  target: { shell: string; engine?: string; selfEngine?: string } | null,
): { engine: string; shell: string } | null {
  const meshSelfEngine = useSelfEngine()
  const selfEngine = target?.selfEngine ?? meshSelfEngine
  const shell = target?.shell ?? null
  const engine = target?.engine
  const foundKey = useSyncExternalStore(
    subscribeMarks,
    () => {
      if (!shell) return ''
      const found = findNodeTerminalPopout(shell, engine, undefined, selfEngine)
      return found ? `${found.label}\0${found.engine}\0${found.shell}` : ''
    },
    () => '',
  )
  const parsed = foundKey
    ? (() => {
        const [label = '', foundEngine = '', foundShell = ''] = foundKey.split('\0')
        return { label, engine: foundEngine, shell: foundShell }
      })()
    : null
  const foundLabel = parsed?.label ?? null
  const foundEngine = parsed?.engine ?? null
  const foundShell = parsed?.shell ?? null
  useEffect(() => {
    if (!foundLabel || foundEngine === null || !foundShell || !isTauri()) return
    const popTarget = { kind: 'node-terminal', engine: foundEngine, shell: foundShell } as const
    let cancelled = false
    const verify = () => {
      void popoutOpen(popTarget).then((open) => {
        if (!cancelled && !open) takeNodeTerminalPopout(foundLabel)
      })
    }
    verify()
    window.addEventListener('focus', verify)
    const off = onPopoutClosed((closed) => {
      if (closed === foundLabel) takeNodeTerminalPopout(foundLabel)
    })
    return () => {
      cancelled = true
      window.removeEventListener('focus', verify)
      void off.then((u) => u())
    }
  }, [foundLabel, foundEngine, foundShell])
  return parsed ? { engine: parsed.engine, shell: parsed.shell } : null
}

/** "Open in new window" for one terminal; nothing where no second window exists. */
export function PopoutTerminalButton({ session, job, className }: JobRef & { className?: string }) {
  if (!canPopout()) return null
  return (
    <Button
      variant="ghost"
      className={cn('size-9 shrink-0 rounded-lg text-fg-secondary pointer-coarse:size-11', className)}
      aria-label="Open in new window"
      onClick={() => void openPopout({ kind: 'pty', session, job })}
    >
      <AppWindow className="size-5" />
    </Button>
  )
}

export type TerminalProps = {
  label: string
  popped?: boolean
  /** Mesh id of the engine running the PTY job; unset: the connected engine. */
  engine?: string
  /** Once, when the stream's `exit` chunk arrives. */
  onExit?: () => void
  /** 183 §4.3: the run's live output stays on another engine (`-32014`); its id. */
  onElsewhere?: (owner: string) => void
  /** Called if a standalone shell stream drops or fails to attach. */
  onDisconnect?: (reason: string) => void
  /** Hide the footer status line (when a parent window owns its own status chrome). */
  hideStatus?: boolean
  className?: string
} & ((JobRef & { source?: undefined }) | { source: TerminalSource; session?: undefined; job?: undefined })

/**
 * One PTY or standalone shell in an xterm: the source streams bytes (`subscribe_pty` / `subscribe_shell` / `cell_attach`),
 * xterm emulates, keystrokes go back as bytes (`pty_input` / `shell_input` / `cell_input`). A pty or shell source's grid
 * follows the container (`pty_resize` / `shell_resize` → SIGWINCH); a cell source's kernel PTY is fixed 100×30 (171 §7.4)
 * and is never resized. Below it the mobile key strip and the status line (`label` · size · exit). `popped`: this is the
 * window's whole content — for a `pty` source it owns the PTY's size (leaves the `mark`, restores the default grid on close)
 * and titles the window.
 */
export function Terminal({ session, job, engine, label, popped = false, source, onExit, onElsewhere, onDisconnect, hideStatus = false, className }: TerminalProps) {
  const api = useApi()
  const client = useConnection((s) => s.client)
  const keys = useNeedsTerminalKeys()
  const keysRef = useRef(keys)
  keysRef.current = keys
  const host = useRef<HTMLDivElement>(null)
  const termRef = useRef<Xterm>(null)
  const sendRef = useRef<(d: string) => void>(null)
  const onExitRef = useRef(onExit)
  const onElsewhereRef = useRef(onElsewhere)
  const onDisconnectRef = useRef(onDisconnect)
  const [elsewhere, setElsewhere] = useState<string | null>(null)
  const elsewhereLabel = useEngineLabel(elsewhere ?? '')
  const [disconnected, setDisconnected] = useState<string | null>(null)
  const [exit, setExit] = useState<JobExit | null>(null)
  const [size, setSize] = useState('')
  // A cell source's height (171F B12): rows shown and the measured row height (px, 0 until xterm has rendered).
  const [rows, setRows] = useState(CELL_MIN_ROWS)
  const [rowH, setRowH] = useState(0)
  // The soft keyboard is up while xterm's textarea has focus (mobile toggle).
  const [keyboard, setKeyboard] = useState(false)
  // Stable by value, so an inline `source={{…}}` does not restart the stream every render.
  const run = source?.kind === 'cell' ? source.run : null
  const shellId = source?.kind === 'shell' ? source.shell : null
  const shellEngine = (source?.kind === 'shell' ? source.engine : undefined) || undefined
  const ptySession = source?.kind === 'pty' ? source.session : session
  const ptyJob = source?.kind === 'pty' ? source.job : job
  const ptyEngine = (source?.kind === 'pty' ? source.engine : engine) || undefined
  const src = useMemo<TerminalSource>(
    () =>
      run !== null
        ? { kind: 'cell', run }
        : shellId !== null
          ? { kind: 'shell', shell: shellId, ...(shellEngine ? { engine: shellEngine } : {}) }
          : { kind: 'pty', session: ptySession!, job: ptyJob!, ...(ptyEngine ? { engine: ptyEngine } : {}) },
    [run, shellId, shellEngine, ptySession, ptyJob, ptyEngine],
  )
  useEffect(() => {
    onExitRef.current = onExit
    onElsewhereRef.current = onElsewhere
    onDisconnectRef.current = onDisconnect
  }, [onExit, onElsewhere, onDisconnect])

  useEffect(() => {
    const el = host.current
    if (!el || !client) return
    const ptyRef = src.kind === 'pty' ? src : null
    const shellRef = src.kind === 'shell' ? src : null
    const cellRef = src.kind === 'cell' ? src : null
    const fullBox = ptyRef !== null || shellRef !== null
    setExit(null)
    setElsewhere(null)
    setDisconnected(null)
    setRows(CELL_MIN_ROWS)
    const term = new Xterm({
      theme: XTERM_THEME,
      minimumContrastRatio: 4.5,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
      fontSize: 12,
      scrollback: 5000,
      cursorBlink: true,
      ...(cellRef ? { rows: CELL_ROWS, cols: estimateCellCols(el.clientWidth) } : {}),
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.open(el)
    termRef.current = term
    let applyingReset = false
    let resizeSend: ReturnType<typeof setTimeout> | undefined
    let lastSentRows: number | null = null
    let lastSentCols: number | null = null
    let wire: ReturnType<typeof attachSource> | null = null
    const sendResize = (nextRows: number, nextCols: number, force = false) => {
      if (!wire || wire.ended() || !isVisibleHost(el) || nextRows < 2 || nextCols < 10) return
      const r = Math.min(200, nextRows)
      const c = Math.min(400, nextCols)
      if (!force && r === lastSentRows && c === lastSentCols) return
      lastSentRows = r
      lastSentCols = c
      if (cellRef) {
        void api.cell_resize?.(cellRef.run, r, c)?.catch(() => undefined)
      } else if (ptyRef) {
        void api.pty_resize(ptyRef.session, ptyRef.job, r, c, ...onEngine(ptyRef.engine)).catch(() => undefined)
      } else if (shellRef) {
        void api.shell_resize(shellRef.shell, r, c, ...onEngine(shellRef.engine)).catch(() => undefined)
      }
    }
    const fitNow = () => {
      if (!isVisibleHost(el)) return
      if (fullBox) {
        const prevRows = term.rows
        const prevCols = term.cols
        try {
          fit.fit()
        } catch {
          // xterm throws if fit runs before renderer metrics are ready
          return
        }
        // If mounted hidden (subscribe sent null/null) and the first visible fit keeps xterm's
        // existing dimensions, onResize won't fire — send the real size now.
        if (wire && lastSentRows === null && !applyingReset && term.rows === prevRows && term.cols === prevCols) {
          sendResize(term.rows, term.cols, false)
        }
        return
      }
      // Cell source: fit columns to the container width while keeping the 30-row grid (the box
      // grows vertically 12→30 rows, max-h-[60vh]) so ResizeObserver never enters a height feedback loop.
      try {
        const proposed = fit.proposeDimensions()
        const nextCols =
          proposed && Number.isFinite(proposed.cols) && proposed.cols > 0
            ? Math.min(400, Math.max(10, proposed.cols))
            : null
        if (nextCols !== null && (nextCols !== term.cols || term.rows !== CELL_ROWS)) {
          term.resize(nextCols, CELL_ROWS)
        }
      } catch {
        // xterm throws if fit runs before renderer metrics are ready
      }
    }
    const pushSize = (force = false) => {
      if (!isVisibleHost(el)) return
      const prevRows = term.rows
      const prevCols = term.cols
      fitNow()
      if (fullBox && (term.rows !== prevRows || term.cols !== prevCols)) {
        setSize(`${term.cols}×${term.rows}`)
      }
      if (!fullBox) return
      if (force || term.rows !== lastSentRows || term.cols !== lastSentCols) {
        clearTimeout(resizeSend)
        sendResize(term.rows, term.cols, force)
      }
    }
    const visibleOnMount = isVisibleHost(el)
    fitNow()
    // A touch/software keyboard covers half the terminal: tap (or the keyboard button) asks for it.
    if (!keysRef.current) term.focus()
    const ta = term.textarea!
    const focused = () => {
      setKeyboard(true)
      pushSize(true)
    }
    const blurred = () => setKeyboard(false)
    const onWindowFocus = () => pushSize(true)
    const onVisibilityChange = () => {
      if (typeof document !== 'undefined' && document.visibilityState === 'visible') pushSize(true)
    }
    const onPointerDown = () => pushSize(true)
    ta.addEventListener('focus', focused)
    ta.addEventListener('blur', blurred)
    window.addEventListener('focus', onWindowFocus)
    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      document.addEventListener('visibilitychange', onVisibilityChange)
    }
    el.addEventListener('pointerdown', onPointerDown)
    // ponytail: xterm 6.0 lost touch scrolling (xtermjs/xterm.js#5489, fixed in 7); drag → scrollLines until then.
    let touchY: number | null = null
    const drag = (e: TouchEvent) => {
      const t = e.touches[0]
      if (!t || e.touches.length !== 1) return
      const y = t.clientY
      if (e.type === 'touchstart' || touchY === null) {
        touchY = y
        return
      }
      const lines = Math.trunc((touchY - y) / (el.clientHeight / term.rows))
      if (lines !== 0) {
        term.scrollLines(lines)
        touchY = y
        e.preventDefault()
      }
    }
    el.addEventListener('touchstart', drag, { passive: true })
    el.addEventListener('touchmove', drag, { passive: false })
    let fitFrame = 0
    const scheduleFit = () => {
      cancelAnimationFrame(fitFrame)
      fitFrame = requestAnimationFrame(fitNow)
    }
    if (visibleOnMount || cellRef) {
      lastSentRows = term.rows
      lastSentCols = term.cols
    }
    // Refit xterm smoothly on every frame during a resize, while debouncing resize RPC (SIGWINCH)
    // until the drag settles; pty and shell keep their real current size when the viewer closes.
    const resized = term.onResize(({ rows: nextRows, cols: nextCols }) => {
      if (fullBox) setSize(`${nextCols}×${nextRows}`)
      if (applyingReset) return
      clearTimeout(resizeSend)
      if (!wire || wire.ended() || !isVisibleHost(el) || nextRows < 2 || nextCols < 10) return
      const r = Math.min(200, nextRows)
      const c = Math.min(400, nextCols)
      resizeSend = setTimeout(() => {
        sendResize(r, c, false)
      }, REFIT_MS)
    })
    wire = attachSource(
      src,
      term,
      api,
      client,
      (e) => {
        setExit(e)
        onExitRef.current?.()
      },
      (owner) => {
        setElsewhere(owner)
        onElsewhereRef.current?.(owner)
      },
      (r, c) => {
        lastSentRows = r
        lastSentCols = c
        if (!isVisibleHost(el)) return
        applyingReset = true
        try {
          fitNow()
        } finally {
          applyingReset = false
        }
        if (fullBox) setSize(`${term.cols}×${term.rows}`)
        if (term.rows !== r || term.cols !== c) {
          clearTimeout(resizeSend)
          sendResize(term.rows, term.cols, true)
        }
      },
      (reason) => {
        setDisconnected(reason)
        onDisconnectRef.current?.(reason)
      },
      {
        initialSize: fullBox
          ? visibleOnMount
            ? { rows: term.rows, cols: term.cols }
            : { rows: null, cols: null }
          : undefined,
        onResetResize: (applying) => {
          applyingReset = applying
        },
      },
    )
    sendRef.current = wire.send
    if (fullBox) setSize(`${term.cols}×${term.rows}`)
    let disposed = false
    const ro = new ResizeObserver(scheduleFit)
    ro.observe(el)
    scheduleFit()
    if (typeof document !== 'undefined' && document.fonts?.ready) {
      void document.fonts.ready.then(() => {
        if (!disposed) scheduleFit()
      })
    }
    // Cell source: grow vertically to the rows in use (12→30 rows) while columns track container width.
    const grow = () => {
      const b = term.buffer.active
      const used = b.type === 'alternate' || b.baseY > 0 ? CELL_ROWS : b.cursorY + 1
      setRows((r) => Math.max(r, liveRows(used, CELL_MIN_ROWS, CELL_ROWS)))
      const screen = el.querySelector('.xterm-screen')?.getBoundingClientRect().height ?? 0
      if (screen > 0) setRowH(screen / term.rows)
    }
    const parsed = cellRef ? term.onWriteParsed(grow) : null
    if (cellRef) grow()
    if (ptyRef && popped) setPopoutMark(ptyRef)
    // Leaving: release the popout window ownership mark without forcibly resizing the live terminal.
    const leave = () => {
      if (ptyRef && popped) clearPopoutMark(ptyRef)
    }
    window.addEventListener('pagehide', leave)
    window.addEventListener('beforeunload', leave)
    return () => {
      disposed = true
      wire?.dispose()
      ro?.disconnect()
      clearTimeout(resizeSend)
      cancelAnimationFrame(fitFrame)
      parsed?.dispose()
      resized?.dispose()
      ta.removeEventListener('focus', focused)
      ta.removeEventListener('blur', blurred)
      window.removeEventListener('focus', onWindowFocus)
      if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
        document.removeEventListener('visibilitychange', onVisibilityChange)
      }
      el.removeEventListener('pointerdown', onPointerDown)
      el.removeEventListener('touchstart', drag)
      el.removeEventListener('touchmove', drag)
      window.removeEventListener('pagehide', leave)
      window.removeEventListener('beforeunload', leave)
      leave()
      termRef.current = null
      sendRef.current = null
      term.dispose()
      setKeyboard(false)
    }
  }, [src, client, api, popped])

  const status = [label, size, exit && exitText(exit), disconnected && `disconnected (${disconnected})`, elsewhere !== null && `live output on ${elsewhereLabel}`]
    .filter(Boolean)
    .join(' · ')
  useEffect(() => {
    if (popped && src.kind !== 'shell') document.title = status
  }, [popped, src.kind, status])

  const resizable = src.kind === 'pty' || src.kind === 'shell'
  const sendToolbarKey = (k: Key) => {
    if (src.kind === 'pty') void api.pty_input(src.session, src.job, null, [k], ...onEngine(src.engine)).catch(() => undefined)
    else if (src.kind === 'shell') void api.shell_input(src.shell, null, [k], ...onEngine(src.engine)).catch(() => undefined)
  }
  return (
    <>
      <div
        // A cell box fills the card width (columns track the container) and grows vertically with the rows in use
        // up to the caller's max-height, with `flex-col-reverse` keeping the bottom cursor row in view.
        className={cn(
          'relative min-h-0 min-w-0 flex-1 rounded-md',
          src.kind === 'cell' ? 'flex flex-col-reverse overflow-y-auto overflow-x-hidden p-1' : 'overflow-hidden',
          className,
        )}
        // `colorScheme`: the box's scrollbars match the soot canvas on a light app theme too.
        style={{ backgroundColor: BG, color: FG, colorScheme: 'dark' }}
      >
        <div
          ref={host}
          {...noSidebarSwipe}
          className={src.kind === 'cell' ? 'w-full min-w-0 shrink-0 overflow-hidden' : 'absolute inset-1 overflow-hidden'}
          // The rows in use of the 30-row grid; ~15 px a 12 px row until xterm has measured one.
          style={src.kind === 'cell' ? { height: rows * (rowH || 15) } : undefined}
        />
      </div>
      {keys && !exit && !disconnected && (
        <div className="flex gap-1 overflow-x-auto" role="group" aria-label="Terminal keys">
          <Button
            variant={keyboard ? 'secondary' : 'outline'}
            size="sm"
            tabIndex={-1}
            className={cn('touch-manipulation', resizable ? 'h-11 min-w-11' : 'h-12 min-w-12')}
            aria-pressed={keyboard}
            aria-label={keyboard ? 'Hide keyboard' : 'Show keyboard'}
            onPointerDown={(e) => e.preventDefault()}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => (keyboard ? termRef.current?.blur() : termRef.current?.focus())}
          >
            <Keyboard />
          </Button>
          {resizable
            ? TOOLBAR.map(([text, k]) => (
                <Button
                  key={text}
                  variant="outline"
                  size="sm"
                  tabIndex={-1}
                  className="h-11 min-w-11 touch-manipulation font-mono"
                  onPointerDown={(e) => e.preventDefault()}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => sendToolbarKey(k)}
                >
                  {text}
                </Button>
              ))
            : CELL_KEYS.map(([text, seq]) => (
                <Button
                  key={text}
                  variant="outline"
                  size="sm"
                  tabIndex={-1}
                  className="h-12 min-w-12 touch-manipulation font-mono"
                  onPointerDown={(e) => e.preventDefault()}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => sendRef.current?.(seq(termRef.current?.modes.applicationCursorKeysMode ?? false))}
                >
                  {text}
                </Button>
              ))}
        </div>
      )}
      {/* A cell's terminal lives in a note's editor: no live region there (the cell announces its run, CELLHIST). */}
      {!hideStatus && (
        <p aria-live={resizable ? 'polite' : undefined} className={cn('truncate text-xs text-fg-secondary', (exit || disconnected) && 'text-warning')} title={status}>
          {status}
        </p>
      )}
    </>
  )
}

/** `/pty/$session/$job` in its own window (popout: frameless, full height) or in-page on a phone (with a header to close back to the chat). Stays up after the job exits (the final screen is the point). */
export function PoppedTerminal({ session, job }: JobRef) {
  const api = useApi()
  const navigate = useNavigate()
  const { data: terminals = [] } = useQuery(terminalsQuery(api, session))
  const current = terminals.find((t) => t.id === job && t.session === session)
  const label = labelOf(current, { session, job })
  const popped = isPopout()
  const close = () => void navigate({ to: '/c/$session', params: { session } })
  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      {!popped && (
        <header data-terminal-header="" className="flex h-[52px] shrink-0 items-center gap-1 border-b px-2">
          <div className="flex min-w-0 flex-1 flex-col justify-center px-1">
            <span className="truncate text-sm font-medium" title={`Terminal · ${job}`}>
              Terminal · {job}
            </span>
            {label !== job && <span className="truncate text-xs text-fg-tertiary">{label}</span>}
          </div>
          <Button variant="ghost" size="icon" className="shrink-0 rounded-lg text-fg-secondary" aria-label="Close terminal" onClick={close}>
            <X className="size-5" />
          </Button>
        </header>
      )}
      <div className="flex min-h-0 flex-1 flex-col gap-2 p-2">
        <Terminal session={session} job={job} label={label} popped={popped} />
      </div>
    </div>
  )
}

/** The session's terminals and its subagents' (`terminalsQuery`), polled while the caller is mounted. */
export function useTerminals(session: string): TerminalSummary[] {
  const api = useApi()
  const { data = [] } = useQuery(terminalsQuery(api, session))
  return data
}

/** Picks one of `session`'s `terminals`; `job` is the picked one. */
export function TerminalSelect({
  session,
  terminals,
  job,
  onPick,
  className,
}: {
  session: string
  terminals: TerminalSummary[]
  job: JobRef | null
  onPick(job: JobRef): void
  className?: string
}) {
  return (
    <select
      aria-label="Terminal"
      className={cn('h-9 min-w-0 rounded-md border border-border-subtle bg-background px-2 text-sm pointer-coarse:h-11', className)}
      value={job ? `${job.session}/${job.job}` : ''}
      onChange={(e) => {
        const t = terminals.find((x) => `${x.session}/${x.id}` === e.target.value)
        if (t) onPick({ session: t.session, job: t.id })
      }}
    >
      {terminals.length === 0 && <option value="">No terminals in this session</option>}
      {terminals.map((t) => (
        <option key={`${t.session}/${t.id}`} value={`${t.session}/${t.id}`}>
          {t.name ?? t.command}
          {t.session !== session ? ' (subagent)' : ''} · {t.state}
        </option>
      ))}
    </select>
  )
}

/** Brings `job`'s own window forward (it is showing there, `usePoppedElsewhere`); if that window is already gone (stale mark), clears the mark so this pane takes over in place. */
export function FocusWindowButton({ session, job }: JobRef) {
  const focus = async () => {
    const target = { kind: 'pty', session, job } as const
    if (isTauri() && !(await popoutOpen(target))) {
      clearPopoutMark({ session, job })
      return
    }
    await openPopout(target)
  }
  return (
    <Button variant="outline" size="sm" onClick={() => void focus()}>
      Focus window
    </Button>
  )
}

/**
 * The picked terminal: a placeholder when none, a stub while it shows in its own window (with Focus window unless the
 * caller shows it elsewhere: `focus={false}`), else the xterm.
 */
export function TerminalScreen({ terminals, job, focus = true, checkPopout = true }: { terminals: TerminalSummary[]; job: JobRef | null; focus?: boolean; checkPopout?: boolean }) {
  const elsewhere = usePoppedElsewhere(checkPopout ? job : null)
  const current = terminals.find((t) => t.id === job?.job && t.session === job?.session)
  if (!job)
    return (
      <>
        <div className="flex min-h-0 flex-1 rounded-md p-4 text-sm" style={{ backgroundColor: BG, color: FG }}>
          Pick a terminal.
        </div>
        <p className="truncate text-xs text-fg-secondary">No terminals</p>
      </>
    )
  if (elsewhere)
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 rounded-md p-4 text-sm" style={{ backgroundColor: BG, color: FG }}>
        <p>{labelOf(current, job)} · opened in its own window</p>
        {focus && <FocusWindowButton {...job} />}
      </div>
    )
  return <Terminal key={`${job.session}/${job.job}`} session={job.session} job={job.job} label={labelOf(current, job)} />
}

/** The dialog / sheet body: the picker and pop-out over the picked terminal (the first until one is picked). */
function Body({ session }: { session: string }) {
  const [job, setJob] = useState<JobRef | null>(null)
  const terminals = useTerminals(session)
  const first = terminals[0]
  useEffect(() => {
    if (!job && first) setJob({ session: first.session, job: first.id })
  }, [job, first])

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-2">
      <div className="flex gap-2">
        <TerminalSelect session={session} terminals={terminals} job={job} onPick={setJob} className="flex-1" />
        {job && <PopoutTerminalButton {...job} />}
      </div>
      <TerminalScreen terminals={terminals} job={job} />
    </div>
  )
}

/**
 * The session's PTY jobs (51 §7.3, 55 §4) in a real terminal. Dialog on desktop, full-height sheet on mobile; beside the
 * chat as the `terminals` tile where the layout tiles (`openTerminalsTile`). Streams only while open. `/terminals`
 * reaches it through the `theuth:terminals` window event.
 */
export function TerminalViewer({ session, open, onOpenChange }: { session: string; open: boolean; onOpenChange(o: boolean): void }) {
  const mobile = useIsMobile()
  useEffect(() => {
    const h = (e: Event) => {
      if ((e as CustomEvent<{ session?: string }>).detail?.session !== session) return
      if (!tileable(session) || openTerminalsTile(session) === null) onOpenChange(true)
    }
    window.addEventListener('theuth:terminals', h)
    return () => window.removeEventListener('theuth:terminals', h)
  }, [session, onOpenChange])
  if (mobile)
    return (
      <Sheet open={open} onOpenChange={onOpenChange}>
        <SheetContent side="bottom" showCloseButton={false} className="top-0 bottom-auto h-[var(--visible-band,100dvh)] gap-0 overflow-hidden">
          <div className="flex h-12 shrink-0 items-center border-b border-border-subtle px-4">
            <SheetTitle className="text-base">Terminals</SheetTitle>
            <SheetClose className="ml-auto flex size-11 items-center justify-center rounded-full text-fg-secondary active:bg-layer-3">
              <span aria-hidden>✕</span>
              <span className="sr-only">Close</span>
            </SheetClose>
          </div>
          {open && <Body session={session} />}
        </SheetContent>
      </Sheet>
    )
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="top-[calc(var(--visible-band,100dvh)/2)] flex h-[min(85vh,calc(var(--visible-band,100dvh)-2rem))] max-w-[95vw] flex-col gap-0 p-0 pt-10 sm:max-w-[95vw]" onOpenAutoFocus={(e) => e.preventDefault()}>
        <DialogTitle className="sr-only">Terminals</DialogTitle>
        {open && <Body session={session} />}
      </DialogContent>
    </Dialog>
  )
}

/**
 * The session (or its subtree) has a PTY: a live `JobStarted.pty` or a retained terminal found on load, the same way
 * the globe follows the first `browser_*` call.
 */
export function useHasTerminals(session: string | null): boolean {
  const canQuery1 = useQuerySupport(["list_terminals"])
  const api = useApi()
  const live = useSessionField(session ?? '', 'terminal')
  const { data } = useQuery({
    queryKey: queryKeys.terminals(session ?? ''),
    queryFn: () => api.list_terminals(session ?? '', true),
    enabled: canQuery1 && (session !== null && !live),
    staleTime: Infinity,
  })
  return live || (data?.length ?? 0) > 0
}

/**
 * The tray's Terminals tile (`children` in a plain button styled by `className`) opening `TerminalViewer`, which the
 * header owns; shown once `useHasTerminals`. ⌥-click opens the session's first terminal in its own window instead (the
 * POPOUT ⌥ convention).
 */
/** `drag`: the press-drag that opens the terminals in a pane (`usePayloadDrag`), spread on the button. */
export function TerminalButton({ session, onOpen, className, drag, children }: { session: string; onOpen(): void; className?: string; drag?: PressDragProps | Record<string, never>; children: ReactNode }) {
  const api = useApi()
  if (!useHasTerminals(session)) return null
  const open = (popout: boolean) => {
    if (!popout || !canPopout()) return onOpen()
    void api
      .list_terminals(session, true)
      .then((ts) => (ts[0] ? openPopout({ kind: 'pty', session: ts[0].session, job: ts[0].id }) : onOpen()))
      .catch(onOpen)
  }
  return (
    <button type="button" className={className} aria-label="Terminals" title="Terminals" onClick={(e) => open(e.altKey)} {...drag}>
      {children}
    </button>
  )
}

/*
 * Interaction trace: an OPT-IN recorder for "I clicked and nothing happened" reports (qa: an inactive tab's × that only activates the
 * tab; Open in CLI on a subagent's chat that closes the menu and opens nothing). Off by default: when off nothing is attached and
 * `trace()` returns at once. It records ids, element roles and booleans only: never message text, terminal output, input values,
 * typed characters (a printable key is just `char`) or secrets.
 *
 * ── qa steps (release build, no developer tools needed) ───────────────────────────────────────────────────────────────────────
 *  1. Settings › General › App › "Interaction trace": switch it ON. (The switch sets localStorage `theuth.trace=1`; setting that key
 *     by hand or opening the UI with `?theuth.trace=1` does the same, and another window's change arrives as a `storage` event.)
 *  2. Reproduce ONE bug, one action at a time, with the window in front:
 *       A. Two Terminal tabs in a panel, pointer on the first (inactive) tab: click its × once. Note whether the tab closed.
 *       B. In a subagent's chat (selected under its parent in the sidebar): ⋯ ("Session menu") › Open in CLI, one click. Note whether
 *          a terminal tile opened. Then do the same in the parent chat.
 *  3. Settings › General › App › "Interaction trace" › "Copy trace", paste it into the report with what you saw (closed / did not).
 *     The same records also go, while the switch is on, to the engine log, one `ui-trace` line every few seconds:
 *     `<data dir>/logs/theuth.log.<date>` (default data dir `~/.theuth`), grep `ui-trace`.
 *  4. Switch it OFF again. The buffer (the last 500 records) lives in `window.__theuthTrace` while the page is open.
 *
 * ── what a record says ────────────────────────────────────────────────────────────────────────────────────────────────────────
 *   ptr.down / ptr.up / ptr.click   window-capture view of a pointer event: `tag` (target), `part` (Trellis `data-trellis-part`: `tab`,
 *                                   `tab-close`, …), `role`, `item` (`data-trace` of the closest marked element, `open-in-cli`, `session-menu`), `view`
 *                                   (tab/tile id, kind only: a view tile's route is dropped), `trusted`, `same` (the target is the node the press began on), `down` (that node is
 *                                   still in the document), `dp` (defaultPrevented once the event finished), `stopped` (propagation cut)
 *   key                             keydown: `key` (named keys only), `item`, `role`, `trusted`
 *   focus.in / focus.out            document focus moves: the node gaining or losing it, `active` = document.activeElement's role/tag
 *   win.blur / win.focus            the window lost or got the key state; `hasFocus`, `visible`
 *   vis                             document.visibilityState changed
 *   panes.activate / panes.close    lib/panes.ts: `tile` and `via` (what the last input event was: `ptr.click:tab-close`, `key:Enter`, …)
 *   menu.openchange                 the Session menu's onOpenChange: `open`, `cause` (the last input event)
 *   cli.enter / cli.exit / cli.done openInCli: `session`, then every early exit with its `reason`, and the final outcome
 */
import { setStartupSink } from '@/lib/startup-marks'

/** 254 P4: the engine scope (the stores, the RPC client) is loaded lazily: `main.tsx` imports this file, and a static
 * import here pulled the whole engine-scope chunk into the entry, ahead of the first frame. */
type EngineScope = typeof import('@/store/engine-scope')
let scopeMod: EngineScope | null = null
const engineScope = (): Promise<EngineScope> =>
  scopeMod ? Promise.resolve(scopeMod) : import('@/store/engine-scope').then((m) => (scopeMod = m))

/** localStorage key and `?` query name that turn the trace on. */
export const TRACE_KEY = 'theuth.trace'
/** The ring buffer's size. */
export const TRACE_MAX = 500
/** One flush to the engine log per this many ms at most (the engine admits 20 `client_log` lines a minute per connection). */
export const FLUSH_MS = 4000
/** `client_log` cuts a message at 2000 chars; a line stays under it. */
const LINE_MAX = 1800
/** The `client_log` source tag (`[a-z0-9-]{1,32}`). */
const SOURCE = 'ui-trace'

export type TraceValue = string | number | boolean | null
export type TraceRecord = { t: number; k: string; [field: string]: TraceValue }

/** The buffer, `window.__theuthTrace`: stable identity, trimmed in place to the last `TRACE_MAX`. */
const buffer: TraceRecord[] = []
let enabled = false
let started = 0
/** Records not yet written to the engine log (the log is a second sink: the buffer is the copy qa pastes). */
let unsent: TraceRecord[] = []
let lost = 0
let timer: ReturnType<typeof setTimeout> | undefined
let listening: (() => void) | undefined

const listeners = new Set<() => void>()
const emit = () => listeners.forEach((l) => l())

export const traceOn = (): boolean => enabled

/** `useSyncExternalStore` subscription for the Settings switch. */
export function subscribeTrace(l: () => void): () => void {
  listeners.add(l)
  return () => listeners.delete(l)
}

/** A value fit for a record: numbers, booleans and null as they are; a string only as an id-like token (no spaces, no markup, at most
 * 80 chars): anything else, a title or a sentence, becomes `?`. */
function safe(v: TraceValue | undefined): TraceValue {
  if (v === undefined) return null
  if (typeof v !== 'string') return v
  return /^[\w:%./@+,-]{0,80}$/.test(v) ? v : '?'
}

/** Record `k` with `fields` (ids, roles, booleans; see the header). A no-op while the trace is off. */
export function trace(k: string, fields: Record<string, TraceValue | undefined> = {}): TraceRecord | null {
  if (!enabled) return null
  const rec: TraceRecord = { t: Math.round(performance.now() - started), k }
  for (const [name, v] of Object.entries(fields)) rec[name] = safe(v)
  buffer.push(rec)
  if (buffer.length > TRACE_MAX) buffer.splice(0, buffer.length - TRACE_MAX)
  unsent.push(rec)
  if (unsent.length > TRACE_MAX) {
    lost += unsent.length - TRACE_MAX
    unsent = unsent.slice(-TRACE_MAX)
  }
  timer ??= setTimeout(flush, FLUSH_MS)
  return rec
}

/** `rec` as one line: `+<ms> <kind> field=value …`. */
const line = (r: TraceRecord): string => {
  const { t, k, ...rest } = r
  return `+${t} ${k}${Object.entries(rest).map(([n, v]) => ` ${n}=${v}`).join('')}`
}

/** The whole buffer, oldest first, one record a line (what "Copy trace" copies). */
export function traceText(): string {
  return `theuth trace ${new Date().toISOString()} records=${buffer.length}\n${buffer.map(line).join('\n')}`
}

/** Write what is unsent to the engine log as one `client_log` line (a handful of records), the rest next time. */
function flush(): void {
  timer = undefined
  if (!enabled || unsent.length === 0) return
  if (!scopeMod) {
    void engineScope().then(flush, () => undefined)
    return
  }
  const api = scopeMod.active().connection.getState().api
  if (!api) {
    timer = setTimeout(flush, FLUSH_MS)
    return
  }
  let text = `trace at=${new Date().toISOString()}${lost ? ` lost=${lost}` : ''}`
  lost = 0
  let n = 0
  for (const r of unsent) {
    const next = `${text} | ${line(r)}`
    if (next.length > LINE_MAX && n > 0) break
    text = next.slice(0, LINE_MAX)
    n++
  }
  unsent = unsent.slice(n)
  // `warn`: the engine's file log always keeps it. A refused call (an engine without `client_log`) drops the line, never the buffer.
  void Promise.resolve(api.client_log('warn', SOURCE, text)).catch(() => undefined)
  if (unsent.length > 0) timer = setTimeout(flush, FLUSH_MS)
}

// ── what the user did last ────────────────────────────────────────────────────────────────────────────────────────────────────

type Last = { kind: string; what: string; at: number; down: Element | null }
let last: Last = { kind: 'none', what: '', at: 0, down: null }
/** An event older than this is not what caused a call (a timer, a route change, the engine). */
const CAUSE_MS = 1500

/** What the last captured input event was, e.g. `ptr.click:tab-close` or `key:Enter`; `none` when it was long ago. */
export function traceVia(): string {
  return performance.now() - last.at > CAUSE_MS || last.kind === 'none' ? 'none' : `${last.kind}${last.what ? `:${last.what}` : ''}`
}

const viewLabel = (id: string | null | undefined): string | null => (id ? leafLabel(id) : null)

/** The roles of `el` that name it without its text: Trellis part, ARIA role, `data-trace`, tag. */
function describe(el: EventTarget | null): { tag: string; part: string | null; role: string | null; item: string | null; view: string | null } {
  if (!(el instanceof Element)) return { tag: el === window ? 'window' : el === document ? 'document' : 'null', part: null, role: null, item: null, view: null }
  return {
    tag: el.tagName.toLowerCase(),
    part: el.closest('[data-trellis-part]')?.getAttribute('data-trellis-part') ?? null,
    role: el.closest('[role]')?.getAttribute('role') ?? null,
    item: el.closest('[data-trace]')?.getAttribute('data-trace') ?? null,
    view: viewLabel(el.closest('[data-view]')?.getAttribute('data-view')),
  }
}

/** A tile or chat id with nothing but its kind (and a terminal's own path): a view tile's id carries the route it shows. */
export function leafLabel(id: string): string {
  if (!id.startsWith('tile:')) return id
  const [, kind = '', host = '', key = ''] = id.split(':')
  let path = ''
  try {
    path = decodeURIComponent(key)
  } catch {
    path = ''
  }
  return /^\/terminal\/[\w-]+\/[\w-]+$/.test(path) ? `tile:${kind}:${path}` : `tile:${kind}${host ? `:${host}` : ''}`
}

const named = (e: KeyboardEvent): string => (e.key.length > 1 || e.key === ' ' ? (e.key === ' ' ? 'Space' : e.key) : 'char')

function listen(): () => void {
  const offs: Array<() => void> = []
  const on = <T extends EventTarget>(target: T, type: string, fn: (e: never) => void, capture = true) => {
    target.addEventListener(type, fn as EventListener, capture)
    offs.push(() => target.removeEventListener(type, fn as EventListener, capture))
  }
  const pointer = (type: 'down' | 'up' | 'click') => (e: MouseEvent) => {
    const d = describe(e.target)
    if (type === 'down') last = { kind: 'ptr.down', what: d.item ?? d.part ?? d.role ?? d.tag, at: performance.now(), down: e.target instanceof Element ? e.target : null }
    else last = { ...last, kind: `ptr.${type}`, what: d.item ?? d.part ?? d.role ?? d.tag, at: performance.now() }
    const rec = trace(`ptr.${type}`, {
      ...d,
      trusted: e.isTrusted,
      same: type === 'down' ? null : last.down === e.target,
      down: type === 'down' ? null : (last.down?.isConnected ?? null),
      button: e.button,
      dp: null,
      stopped: null,
    })
    // Handlers run after this capture listener: what they did to the event is known once dispatch is over.
    if (rec) setTimeout(() => ((rec.dp = e.defaultPrevented), (rec.stopped = e.cancelBubble)), 0)
  }
  on(window, 'pointerdown', pointer('down'))
  on(window, 'pointerup', pointer('up'))
  on(window, 'click', pointer('click'))
  on(window, 'keydown', (e: KeyboardEvent) => {
    const d = describe(e.target)
    last = { kind: 'key', what: named(e), at: performance.now(), down: null }
    trace('key', { key: named(e), item: d.item, role: d.role, tag: d.tag, trusted: e.isTrusted })
  })
  const focus = (type: 'in' | 'out') => (e: FocusEvent) => {
    const a = describe(document.activeElement)
    const d = describe(e.target)
    trace(`focus.${type}`, { tag: d.tag, part: d.part, role: d.role, item: d.item, active: a.role ? `${a.tag}:${a.role}` : a.tag })
  }
  on(document, 'focusin', focus('in'))
  on(document, 'focusout', focus('out'))
  for (const type of ['blur', 'focus'] as const) on(window, type, () => trace(`win.${type}`, { hasFocus: document.hasFocus(), visible: document.visibilityState === 'visible' }), false)
  on(document, 'visibilitychange', () => trace('vis', { state: document.visibilityState }), false)
  return () => offs.forEach((off) => off())
}

/** Turn the trace on or off (the Settings switch; startup and `storage` call it with what localStorage says). Saves it. */
export function setTrace(on: boolean, save = true): void {
  if (save) {
    try {
      if (on) localStorage.setItem(TRACE_KEY, '1')
      else localStorage.removeItem(TRACE_KEY)
    } catch {
      // Storage unavailable: the switch holds for this page only.
    }
  }
  if (on === enabled) return
  enabled = on
  if (on) {
    Object.assign(window, { __theuthTrace: buffer })
    started = performance.now()
    buffer.length = 0
    unsent = []
    lost = 0
    listening = listen()
    trace('trace.on', { visible: document.visibilityState === 'visible', hasFocus: document.hasFocus() })
  } else {
    listening?.()
    listening = undefined
    clearTimeout(timer)
    timer = undefined
    last = { kind: 'none', what: '', at: 0, down: null }
  }
  emit()
}

const flagged = (): boolean => {
  try {
    if (new URLSearchParams(location.search).get(TRACE_KEY) === '1') return true
    return localStorage.getItem(TRACE_KEY) === '1'
  } catch {
    return false
  }
}

/** Boot: expose the buffer, read the flag once, and follow other windows' changes to it. */
export function installTrace(): void {
  Object.assign(window, { __theuthTrace: buffer })
  setTrace(flagged(), false)
  window.addEventListener('storage', (e) => {
    if (e.key === TRACE_KEY || e.key === null) setTrace(flagged(), false)
  })
  // 254 §7: the startup marks go to the engine log (source `startup`) once the active engine's API is wired.
  void engineScope().then(({ active }) => {
    const wire = () => {
      const api = active().connection.getState().api
      if (!api) return false
      setStartupSink((line) => api.client_log('info', 'startup', line))
      return true
    }
    if (!wire()) {
      const off = active().connection.subscribe(() => {
        if (wire()) off()
      })
    }
  }, () => undefined)
}

/** The Session menu's `onOpenChange`, with the input event that caused it. */
export const traceMenu = (menu: string, open: boolean): void => void trace('menu.openchange', { menu, open, cause: traceVia() })

/** Test seam: forget everything and detach. */
export function resetTrace(): void {
  setTrace(false, false)
  buffer.length = 0
  unsent = []
  lost = 0
}
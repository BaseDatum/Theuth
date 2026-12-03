// Node environment (no DOM): the wire is driven through `attachSource` with a fake xterm; the key row and
// Terminal mount lifecycle are checked via static markup and a lightweight client hook driver (171 §7.4, §11.6).
import { createElement, type ReactElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { PtyChunk } from "@/rpc/bindings/method.agent.output"
import { RpcError } from '@/rpc/client'

type EffectSlot = { deps?: readonly unknown[]; cleanup?: (() => void) | void; fn: () => (() => void) | void }
type HookState = {
  slots: unknown[]
  cursor: number
  effects: EffectSlot[]
  unsubs: (() => void)[]
  onNotify: () => void
}
let activeHooks: HookState | null = null

vi.mock('react', async (original) => {
  const actual = await original<typeof import('react')>()
  return {
    ...actual,
    useRef<T>(initial: T) {
      if (!activeHooks) return actual.useRef(initial)
      const i = activeHooks.cursor++
      if (!(i in activeHooks.slots)) activeHooks.slots[i] = { current: initial }
      return activeHooks.slots[i] as { current: T }
    },
    useState<T>(initial: T | (() => T)) {
      if (!activeHooks) return actual.useState(initial)
      const h = activeHooks
      const i = h.cursor++
      if (!(i in h.slots)) h.slots[i] = typeof initial === 'function' ? (initial as () => T)() : initial
      const setState = (next: T | ((prev: T) => T)) => {
        const prev = h.slots[i] as T
        h.slots[i] = typeof next === 'function' ? (next as (p: T) => T)(prev) : next
      }
      return [h.slots[i] as T, setState] as const
    },
    useMemo<T>(factory: () => T, deps: readonly unknown[]) {
      if (!activeHooks) return actual.useMemo(factory, deps)
      const i = activeHooks.cursor++
      const prev = activeHooks.slots[i] as { value: T; deps: readonly unknown[] } | undefined
      if (prev && prev.deps.length === deps.length && prev.deps.every((d, idx) => Object.is(d, deps[idx]))) {
        return prev.value
      }
      const value = factory()
      activeHooks.slots[i] = { value, deps }
      return value
    },
    useEffect(fn: () => (() => void) | void, deps?: readonly unknown[]) {
      if (!activeHooks) return actual.useEffect(fn, deps)
      const i = activeHooks.cursor++
      const prev = activeHooks.slots[i] as EffectSlot | undefined
      const changed =
        !prev ||
        !deps ||
        !prev.deps ||
        prev.deps.length !== deps.length ||
        prev.deps.some((d, idx) => !Object.is(d, deps[idx]))
      if (changed) {
        const next: EffectSlot = { deps, cleanup: prev?.cleanup, fn }
        activeHooks.slots[i] = next
        activeHooks.effects.push(next)
      }
    },
    useSyncExternalStore<T>(
      subscribe: (onStoreChange: () => void) => () => void,
      getSnapshot: () => T,
      getServerSnapshot?: () => T,
    ): T {
      if (!activeHooks) return actual.useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot)
      const h = activeHooks
      const i = h.cursor++
      if (!(i in h.slots)) {
        const unsub = subscribe(h.onNotify)
        h.slots[i] = unsub
        h.unsubs.push(unsub)
      }
      return getSnapshot()
    },
  }
})

const api = {
  cell_input: vi.fn(async () => null),
  cell_resize: vi.fn(async () => null),
  pty_input: vi.fn(async () => null),
  pty_resize: vi.fn(async () => null),
  shell_input: vi.fn(async () => null),
  shell_resize: vi.fn(async () => null),
}
const unsub = vi.fn(async () => undefined)
const client = { stream: vi.fn(async <T,>(_m: string, _p: unknown[], _u: string, _on: (c: T) => void) => unsub) }
const touch = vi.fn(() => false)
const mockDesktop = vi.fn(() => false)
const mockIos = vi.fn(() => false)
const mockMobile = vi.fn(() => false)
const popped = vi.fn(() => false)
const navigate = vi.fn()

let hwConnected = false
let hwEventCb: ((connected: boolean) => void) | null = null
const mockHardwareKeyboardConnected = vi.fn(async () => hwConnected)
const mockOnHardwareKeyboard = vi.fn(async (cb: (connected: boolean) => void) => {
  hwEventCb = cb
  return () => {}
})

const { xtermSpies, MockXterm, MockFitAddon } = vi.hoisted(() => {
  const xtermSpies = {
    constructed: vi.fn(),
    open: vi.fn(),
    focus: vi.fn(),
    dispose: vi.fn(),
    loadAddon: vi.fn(),
    resize: vi.fn(),
    lastTerm: null as null | {
      rows: number
      cols: number
      textarea: {
        addEventListener: ReturnType<typeof vi.fn>
        removeEventListener: ReturnType<typeof vi.fn>
        dispatch: (event: string) => void
        listenerCount: (event: string) => number
      }
      triggerResize: (cols: number, rows: number) => void
    },
    proposed: { cols: 100, rows: 30 } as { cols: number; rows: number } | undefined,
  }
  class MockXterm {
    rows: number
    cols: number
    private taListeners = new Map<string, Set<() => void>>()
    textarea = {
      addEventListener: vi.fn((event: string, cb: () => void) => {
        let set = this.taListeners.get(event)
        if (!set) {
          set = new Set()
          this.taListeners.set(event, set)
        }
        set.add(cb)
      }),
      removeEventListener: vi.fn((event: string, cb: () => void) => {
        this.taListeners.get(event)?.delete(cb)
      }),
      dispatch: (event: string) => {
        for (const cb of [...(this.taListeners.get(event) ?? [])]) cb()
      },
      listenerCount: (event: string) => this.taListeners.get(event)?.size ?? 0,
    }
    modes = { applicationCursorKeysMode: false }
    buffer = { active: { type: 'normal', baseY: 0, cursorY: 0 } }
    parser = { registerCsiHandler: vi.fn(), registerOscHandler: vi.fn() }
    private resizeListeners: Array<(size: { rows: number; cols: number }) => void> = []
    constructor(opts?: { rows?: number; cols?: number }) {
      this.rows = opts?.rows ?? 30
      this.cols = opts?.cols ?? 100
      xtermSpies.constructed(opts)
      xtermSpies.lastTerm = this
    }
    loadAddon(addon: unknown) {
      xtermSpies.loadAddon(addon)
    }
    open(el: unknown) {
      xtermSpies.open(el)
    }
    focus() {
      xtermSpies.focus()
    }
    blur() {}
    reset() {}
    resize(cols: number, rows: number) {
      this.cols = cols
      this.rows = rows
      xtermSpies.resize(cols, rows)
      for (const cb of this.resizeListeners) cb({ rows, cols })
    }
    triggerResize(cols: number, rows: number) {
      this.resize(cols, rows)
    }
    write(_data: unknown, cb?: () => void) {
      cb?.()
    }
    scrollLines() {}
    onData() {
      return { dispose: vi.fn() }
    }
    onResize(cb: (size: { rows: number; cols: number }) => void) {
      this.resizeListeners.push(cb)
      return {
        dispose: vi.fn(() => {
          this.resizeListeners = this.resizeListeners.filter((f) => f !== cb)
        }),
      }
    }
    onWriteParsed() {
      return { dispose: vi.fn() }
    }
    attachCustomKeyEventHandler() {}
    dispose() {
      xtermSpies.dispose()
    }
  }
  class MockFitAddon {
    fit() {
      const term = xtermSpies.lastTerm
      const next = xtermSpies.proposed
      if (term && next && (term.cols !== next.cols || term.rows !== next.rows)) {
        term.triggerResize(next.cols, next.rows)
      }
    }
    proposeDimensions() {
      return xtermSpies.proposed
    }
  }
  return { xtermSpies, MockXterm, MockFitAddon }
})

vi.mock('@xterm/xterm', () => ({ Terminal: MockXterm }))
vi.mock('@xterm/addon-fit', () => ({ FitAddon: MockFitAddon }))
vi.mock('@/lib/rpc', () => ({ useApi: () => api, queryKeys: { terminals: (s: string) => ['terminals', s] } }))
vi.mock('@/store/connection', () => ({ useConnection: (pick: (s: unknown) => unknown) => pick({ client , discovery: { phase: 'legacy' } }) }))
vi.mock('@/store/sessions', async (original) => ({ ...(await original<object>()), useSessionField: () => null }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<object>()),
  touch: () => touch(),
  isDesktop: () => mockDesktop(),
  isIos: () => mockIos(),
}))
vi.mock('@/lib/chord', () => ({ isApple: () => true }))
vi.mock('@/lib/owner', () => ({ useEngineLabel: (owner: string) => owner, useSelfEngine: () => undefined }))
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => navigate }))
vi.mock('@tanstack/react-query', () => ({ useQuery: () => ({ data: [{ id: 'j1', session: 's1', name: 'dev', command: 'bash', state: 'running' }] }) }))
const mockPopoutOpen = vi.fn(async (_t?: unknown) => false)
const mockOpenPopout = vi.fn(async (_t?: unknown) => undefined)
vi.mock('@/lib/popout', () => ({
  POPOUT: null,
  canPopout: () => false,
  findNodeTerminalPopout: () => null,
  isPopout: () => popped(),
  onNodeTerminalPopoutChange: () => () => {},
  openPopout: (t: unknown) => mockOpenPopout(t),
  popoutLabel: (t: { session: string; job: string }) => `popout-pty-${t.session}-${t.job}`,
  popoutOpen: (t: unknown) => mockPopoutOpen(t),
  takeNodeTerminalPopout: () => null,
}))
vi.mock('@/lib/tauri', () => ({
  isTauri: () => false,
  onPopoutClosed: async () => () => {},
  hardwareKeyboardConnected: () => mockHardwareKeyboardConnected(),
  onHardwareKeyboard: (cb: (connected: boolean) => void) => mockOnHardwareKeyboard(cb),
}))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => mockMobile() }))

import { _resetHardwareKeyboardForTest, initHardwareKeyboard } from '@/lib/mobile'
import { attachSource, CELL_KEYS, clearPopoutMark, estimateCellCols, isVisibleHost, liveRows, PoppedTerminal, setPopoutMark, Terminal, type TerminalProps, XTERM_THEME } from './TerminalViewer'

/** The slice of xterm `attachSource` touches. */
const fakeTerm = () => {
  const t = {
    rows: 30,
    cols: 100,
    data: null as ((d: string) => void) | null,
    keys: null as ((e: KeyboardEvent) => boolean) | null,
    reset: vi.fn(),
    resize: vi.fn(),
    write: vi.fn(),
    onData(cb: (d: string) => void) {
      t.data = cb
      return { dispose: vi.fn() }
    },
    attachCustomKeyEventHandler(cb: (e: KeyboardEvent) => boolean) {
      t.keys = cb
    },
    parser: { registerCsiHandler: vi.fn(), registerOscHandler: vi.fn() },
  }
  return t
}

type Term = Parameters<typeof attachSource>[1]
/** Drains the input lane's microtasks (one macrotask turn, not a duration). */
const flush = () => {
  const { promise, resolve } = Promise.withResolvers<void>()
  setTimeout(resolve)
  return promise
}

const onItem = () => client.stream.mock.calls[0]![3] as (c: PtyChunk) => void

let roCallback: (() => void) | null = null
let rafQueue: Array<() => void> = []
let windowListeners = new Map<string, Set<() => void>>()
let documentListeners = new Map<string, Set<() => void>>()
let mockDocVisibilityState: DocumentVisibilityState = 'visible'
let mockComputedStyle: { visibility: string; display: string } = { visibility: 'visible', display: 'block' }

function installClientGlobals() {
  roCallback = null
  rafQueue = []
  windowListeners = new Map()
  documentListeners = new Map()
  mockDocVisibilityState = 'visible'
  mockComputedStyle = { visibility: 'visible', display: 'block' }
  const mql = () => ({
    get matches() {
      return touch()
    },
    addEventListener() {},
    removeEventListener() {},
  })
  Object.defineProperty(globalThis, 'matchMedia', { configurable: true, writable: true, value: mql })
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    writable: true,
    value: {
      matchMedia: mql,
      addEventListener(event: string, cb: () => void) {
        let set = windowListeners.get(event)
        if (!set) {
          set = new Set()
          windowListeners.set(event, set)
        }
        set.add(cb)
      },
      removeEventListener(event: string, cb: () => void) {
        windowListeners.get(event)?.delete(cb)
      },
    },
  })
  Object.defineProperty(globalThis, 'document', {
    configurable: true,
    writable: true,
    value: {
      get visibilityState() {
        return mockDocVisibilityState
      },
      addEventListener(event: string, cb: () => void) {
        let set = documentListeners.get(event)
        if (!set) {
          set = new Set()
          documentListeners.set(event, set)
        }
        set.add(cb)
      },
      removeEventListener(event: string, cb: () => void) {
        documentListeners.get(event)?.delete(cb)
      },
    },
  })
  Object.defineProperty(globalThis, 'getComputedStyle', {
    configurable: true,
    writable: true,
    value: () => mockComputedStyle,
  })
  Object.defineProperty(globalThis, 'ResizeObserver', {
    configurable: true,
    writable: true,
    value: class {
      constructor(cb: () => void) {
        roCallback = cb
      }
      observe() {}
      disconnect() {}
    },
  })
  Object.defineProperty(globalThis, 'requestAnimationFrame', {
    configurable: true,
    writable: true,
    value: (cb: () => void) => {
      rafQueue.push(cb)
      return rafQueue.length
    },
  })
  Object.defineProperty(globalThis, 'cancelAnimationFrame', {
    configurable: true,
    writable: true,
    value: () => {},
  })
}

function clearClientGlobals() {
  // @ts-expect-error clean up Node test globals
  delete globalThis.matchMedia
  // @ts-expect-error clean up Node test globals
  delete globalThis.window
  // @ts-expect-error clean up Node test globals
  delete globalThis.document
  // @ts-expect-error clean up Node test globals
  delete globalThis.getComputedStyle
  // @ts-expect-error clean up Node test globals
  delete globalThis.ResizeObserver
  // @ts-expect-error clean up Node test globals
  delete globalThis.requestAnimationFrame
  // @ts-expect-error clean up Node test globals
  delete globalThis.cancelAnimationFrame
}

/** Mounts `Terminal` with live client hooks + effect tracking, returning HTML and rerender/unmount helpers. */
function mountTerminal(
  props: TerminalProps,
  hostOpts?: { clientWidth?: number; clientHeight?: number; inert?: boolean; visibility?: string; display?: string; visibilityState?: DocumentVisibilityState },
) {
  installClientGlobals()
  if (hostOpts?.visibilityState) mockDocVisibilityState = hostOpts.visibilityState
  if (hostOpts?.visibility) mockComputedStyle.visibility = hostOpts.visibility
  if (hostOpts?.display) mockComputedStyle.display = hostOpts.display
  const hostListeners = new Map<string, Set<() => void>>()
  let inert = hostOpts?.inert ?? false
  const hostEl = {
    clientWidth: hostOpts?.clientWidth ?? 800,
    clientHeight: hostOpts?.clientHeight ?? 600,
    closest: (selector: string) => (selector === '[inert]' && inert ? {} : null),
    addEventListener: vi.fn((event: string, cb: () => void) => {
      let set = hostListeners.get(event)
      if (!set) {
        set = new Set()
        hostListeners.set(event, set)
      }
      set.add(cb)
    }),
    removeEventListener: vi.fn((event: string, cb: () => void) => {
      hostListeners.get(event)?.delete(cb)
    }),
    querySelector: () => null,
  }
  let currentProps = props
  let lastHtml = ''
  const state: HookState = {
    slots: [],
    cursor: 0,
    effects: [],
    unsubs: [],
    onNotify: () => {
      render(currentProps)
    },
  }
  const render = (nextProps: TerminalProps = currentProps) => {
    currentProps = nextProps
    state.cursor = 0
    state.effects = []
    activeHooks = state
    let tree: ReactElement
    try {
      tree = Terminal(currentProps) as ReactElement
    } finally {
      activeHooks = null
    }
    // Bind the `host` ref (`useRef(null)`) once before effects run so `term.open(el)` executes.
    const hostRef = state.slots.find(
      (s): s is { current: unknown } => typeof s === 'object' && s !== null && 'current' in s && s.current === null,
    )
    if (hostRef) hostRef.current = hostEl
    for (const eff of state.effects) {
      eff.cleanup?.()
      eff.cleanup = eff.fn()
    }
    lastHtml = renderToStaticMarkup(tree)
    return lastHtml
  }
  const unmount = () => {
    for (const slot of state.slots) {
      if (typeof slot === 'object' && slot !== null && 'cleanup' in slot && typeof (slot as EffectSlot).cleanup === 'function') {
        ;(slot as EffectSlot).cleanup?.()
      }
    }
    for (const u of state.unsubs) u()
  }
  render(props)
  return {
    html: () => lastHtml,
    hostEl,
    setInert: (v: boolean) => {
      inert = v
    },
    dispatchHost: (event: string) => {
      for (const cb of [...(hostListeners.get(event) ?? [])]) cb()
    },
    hostListenerCount: (event: string) => hostListeners.get(event)?.size ?? 0,
    rerender: (nextProps?: TerminalProps) => render(nextProps),
    unmount,
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  xtermSpies.proposed = { cols: 100, rows: 30 }
  xtermSpies.lastTerm = null
  _resetHardwareKeyboardForTest()
  touch.mockReturnValue(false)
  mockDesktop.mockReturnValue(false)
  mockIos.mockReturnValue(false)
  mockMobile.mockReturnValue(false)
  popped.mockReturnValue(false)
  hwConnected = false
  hwEventCb = null
})

afterEach(() => {
  _resetHardwareKeyboardForTest()
  clearClientGlobals()
})

test('a cell source attaches with cell_attach/cell_detach and types through cell_input as base64 UTF-8', async () => {
  const term = fakeTerm()
  const onExit = vi.fn()
  const wire = attachSource({ kind: 'cell', run: 'run-1' }, term as unknown as Term, api, client, onExit)
  expect(client.stream).toHaveBeenCalledTimes(1)
  expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['cell_attach', ['run-1', 30, 100], 'cell_detach'])
  expect(term.parser.registerCsiHandler).toHaveBeenCalled()

  term.data!('é')
  // 167 D1 through the same lane: ⌥← on a Mac.
  term.keys!({ type: 'keydown', code: 'ArrowLeft', altKey: true, metaKey: false, ctrlKey: false, shiftKey: false, preventDefault() {} } as unknown as KeyboardEvent)
  await flush()
  expect(api.cell_input.mock.calls).toEqual([
    ['run-1', 'w6k='],
    ['run-1', btoa('\x1bb')],
  ])
  expect(api.pty_input).not.toHaveBeenCalled()

  onItem()({ type: 'reset', data: btoa('hi'), rows: 24, cols: 80 })
  expect(term.reset).toHaveBeenCalledTimes(1)
  expect(term.resize).toHaveBeenCalledWith(80, 24)
  expect(term.write).toHaveBeenCalledTimes(1)
  onItem()({ type: 'data', data: btoa('x') })
  expect(term.write).toHaveBeenCalledTimes(2)

  onItem()({ type: 'exit', exit: { exited: 0 } })
  onItem()({ type: 'exit', exit: { exited: 0 } })
  expect(onExit).toHaveBeenCalledTimes(1)
  expect(wire.ended()).toBe(true)
  term.data!('after')
  wire.send('after')
  await flush()
  expect(api.cell_input).toHaveBeenCalledTimes(2)

  wire.dispose()
  await flush()
  expect(unsub).toHaveBeenCalledTimes(1)
  expect(api.pty_resize).not.toHaveBeenCalled()
})

test('the pty source still goes through subscribe_pty and pty_input', async () => {
  const term = fakeTerm()
  attachSource({ kind: 'pty', session: 's', job: 'j' }, term as unknown as Term, api, client, () => {})
  expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_pty', ['s', 'j', 30, 100], 'unsubscribe_pty'])
  term.data!('x')
  await flush()
  expect(api.pty_input).toHaveBeenCalledWith('s', 'j', 'x', null)
  expect(api.cell_input).not.toHaveBeenCalled()
})

test('224: a pty on another engine passes its id as the trailing engine on subscribe_pty and pty_input', async () => {
  const term = fakeTerm()
  attachSource({ kind: 'pty', session: 's', job: 'j', engine: 'node-1' }, term as unknown as Term, api, client, () => {})
  expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_pty', ['s', 'j', 30, 100, 'node-1'], 'unsubscribe_pty'])
  term.data!('x')
  await flush()
  expect(api.pty_input).toHaveBeenCalledWith('s', 'j', 'x', null, 'node-1')
})

test('the cell key row: ↑ ↓ ⏎ Esc Tab ^C raw bytes, arrows per cursor-key mode, 48 px targets, gated by useNeedsTerminalKeys (171 §11.6)', () => {
  const seq = Object.fromEntries(CELL_KEYS)
  expect(seq['↑']!(false)).toBe('\x1b[A')
  expect(seq['↑']!(true)).toBe('\x1bOA')
  expect(seq['↓']!(false)).toBe('\x1b[B')
  expect([seq['⏎']!(false), seq['Esc']!(false), seq['Tab']!(false), seq['^C']!(false)]).toEqual(['\r', '\x1b', '\t', '\x03'])
  expect(btoa(seq['↑']!(false))).toBe('G1tB')

  const noTouch = mountTerminal({ source: { kind: 'cell', run: 'run-1' }, label: 'python' })
  expect(noTouch.html()).not.toContain('Terminal keys')
  noTouch.unmount()

  touch.mockReturnValue(true)
  const coarse = mountTerminal({ source: { kind: 'cell', run: 'run-1' }, label: 'python' })
  const html = coarse.html()
  expect(html).toContain('role="group" aria-label="Terminal keys"')
  for (const [text] of CELL_KEYS) expect(html).toContain(`>${text}<`)
  expect(html).toContain('h-12 min-w-12')
  expect(html).not.toContain('h-11')
  expect(html).toContain('>python<')
  coarse.unmount()
  expect(api.pty_resize).not.toHaveBeenCalled()

  // Desktop shell hides Terminal keys across all sources even when pointer is coarse/touch.
  mockDesktop.mockReturnValue(true)
  const deskPty = mountTerminal({ session: 's', job: 'j', label: 'sh' })
  expect(deskPty.html()).not.toContain('Terminal keys')
  deskPty.unmount()
})

test('iPad without hardware keyboard renders Terminal keys for pty, shell, and cell even on wide layout', async () => {
  mockIos.mockReturnValue(true)
  mockMobile.mockReturnValue(false)
  hwConnected = false
  initHardwareKeyboard()
  await flush()

  const pty = mountTerminal({ session: 's', job: 'j', label: 'sh' })
  expect(pty.html()).toContain('role="group" aria-label="Terminal keys"')
  for (const label of ['Esc', 'Tab', '↑', '↓', '←', '→', '^C']) expect(pty.html()).toContain(`>${label}<`)
  expect(pty.html()).toContain('tabindex="-1"')
  expect(pty.html()).toContain('touch-manipulation')
  pty.unmount()

  const shell = mountTerminal({ source: { kind: 'shell', shell: 'main' }, label: 'cloud' })
  expect(shell.html()).toContain('role="group" aria-label="Terminal keys"')
  for (const label of ['Esc', 'Tab', '↑', '↓', '←', '→', '^C']) expect(shell.html()).toContain(`>${label}<`)
  shell.unmount()

  const cell = mountTerminal({ source: { kind: 'cell', run: 'run-1' }, label: 'python' })
  expect(cell.html()).toContain('role="group" aria-label="Terminal keys"')
  for (const [text] of CELL_KEYS) expect(cell.html()).toContain(`>${text}<`)
  cell.unmount()
})

test('iPad with hardware keyboard connected hides Terminal keys', async () => {
  mockIos.mockReturnValue(true)
  mockMobile.mockReturnValue(false)
  touch.mockReturnValue(true)
  hwConnected = true
  initHardwareKeyboard()
  await flush()

  const pty = mountTerminal({ session: 's', job: 'j', label: 'sh' })
  expect(pty.html()).not.toContain('Terminal keys')
  // With hardware keyboard attached, xterm focuses on mount so typing works immediately.
  expect(xtermSpies.focus).toHaveBeenCalledTimes(1)
  pty.unmount()
})

test('desktop shell hides Terminal keys even when touch() is true', () => {
  mockDesktop.mockReturnValue(true)
  touch.mockReturnValue(true)
  mockMobile.mockReturnValue(true)

  for (const props of [
    { session: 's', job: 'j', label: 'sh' } as TerminalProps,
    { source: { kind: 'shell', shell: 'main' }, label: 'cloud' } as TerminalProps,
    { source: { kind: 'cell', run: 'run-1' }, label: 'python' } as TerminalProps,
  ]) {
    const mounted = mountTerminal(props)
    expect(mounted.html()).not.toContain('Terminal keys')
    mounted.unmount()
  }
})

test('live hardware keyboard attach/detach and viewport crossing 768px toggle toolbar without tearing down xterm', async () => {
  mockIos.mockReturnValue(true)
  mockMobile.mockReturnValue(false)
  hwConnected = false
  initHardwareKeyboard()
  await flush()

  const mounted = mountTerminal({ session: 's', job: 'j', label: 'sh' })
  expect(mounted.html()).toContain('role="group" aria-label="Terminal keys"')
  expect(xtermSpies.constructed).toHaveBeenCalledTimes(1)
  expect(xtermSpies.open).toHaveBeenCalledTimes(1)
  expect(xtermSpies.focus).not.toHaveBeenCalled()
  expect(xtermSpies.dispose).not.toHaveBeenCalled()
  expect(client.stream).toHaveBeenCalledTimes(1)

  // Hot-plug hardware keyboard → toolbar disappears, xterm stays alive.
  hwEventCb!(true)
  expect(mounted.html()).not.toContain('Terminal keys')
  expect(xtermSpies.constructed).toHaveBeenCalledTimes(1)
  expect(xtermSpies.open).toHaveBeenCalledTimes(1)
  expect(xtermSpies.dispose).not.toHaveBeenCalled()
  expect(client.stream).toHaveBeenCalledTimes(1)

  // Resize Stage Manager across 768px → xterm still not torn down or re-opened.
  mockMobile.mockReturnValue(true)
  mounted.rerender()
  expect(mounted.html()).not.toContain('Terminal keys')
  expect(xtermSpies.constructed).toHaveBeenCalledTimes(1)
  expect(xtermSpies.dispose).not.toHaveBeenCalled()
  expect(client.stream).toHaveBeenCalledTimes(1)

  // Unplug hardware keyboard → toolbar returns, xterm still untouched.
  hwEventCb!(false)
  expect(mounted.html()).toContain('role="group" aria-label="Terminal keys"')
  expect(xtermSpies.constructed).toHaveBeenCalledTimes(1)
  expect(xtermSpies.open).toHaveBeenCalledTimes(1)
  expect(xtermSpies.dispose).not.toHaveBeenCalled()
  expect(client.stream).toHaveBeenCalledTimes(1)

  mounted.unmount()
  expect(xtermSpies.dispose).toHaveBeenCalledTimes(1)
})

test('171F B12: a cell terminal opens at 12 rows and grows with the rows in use to the 30-row grid; a pty box keeps its own size', () => {
  expect([liveRows(1, 12, 30), liveRows(12, 12, 30), liveRows(20, 12, 30), liveRows(30, 12, 30), liveRows(31, 12, 30)]).toEqual([12, 12, 20, 30, 30])
  const cell = renderToStaticMarkup(createElement(Terminal, { source: { kind: 'cell', run: 'run-1' }, label: 'bash' }))
  // The rows are the xterm host's height (12 × ~15 px); the box around it has none of its own.
  expect(cell).toContain('height:180px')
  expect(renderToStaticMarkup(createElement(Terminal, { session: 's', job: 'j', label: 'sh' }))).not.toContain('height:')
})

test('cell terminal fills width without horizontal overflow and keeps cursor row scrolled from the bottom', () => {
  const cell = renderToStaticMarkup(createElement(Terminal, { source: { kind: 'cell', run: 'run-1' }, label: 'bash' }))
  const box = cell.match(/^<div class="(?<cls>[^"]*)" style="(?<style>[^"]*)">/)?.groups
  expect(box, cell).toBeDefined()
  const { cls = '', style = '' } = box ?? {}
  expect(style).not.toContain('height')
  expect(cls.split(' ')).toEqual(expect.arrayContaining(['overflow-y-auto', 'overflow-x-hidden', 'flex', 'flex-col-reverse']))
  expect(cell).toContain('w-full min-w-0 shrink-0 overflow-hidden')
  expect(cell).not.toContain('w-max')
})

test('cell terminal loads FitAddon, fits columns on ResizeObserver, and calls debounced cell_resize only when size changes', async () => {
  vi.useFakeTimers()
  try {
    xtermSpies.proposed = { cols: 132, rows: 30 }
    const mounted = mountTerminal({ source: { kind: 'cell', run: 'run-resize' }, label: 'bash' })
    expect(xtermSpies.loadAddon).toHaveBeenCalledTimes(1)
    expect(client.stream).toHaveBeenCalledTimes(1)
    expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['cell_attach', ['run-resize', 30, 132], 'cell_detach'])
    // Initial mount already sent 30x132 on cell_attach -> no redundant cell_resize.
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.cell_resize).not.toHaveBeenCalled()

    // Container widens -> ResizeObserver refits columns to 168 and debounces cell_resize(run, 30, 168).
    xtermSpies.proposed = { cols: 168, rows: 30 }
    roCallback?.()
    for (const fn of rafQueue.splice(0)) fn()
    expect(xtermSpies.resize).toHaveBeenLastCalledWith(168, 30)
    expect(api.cell_resize).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(64)
    expect(api.cell_resize).toHaveBeenCalledTimes(1)
    expect(api.cell_resize).toHaveBeenCalledWith('run-resize', 30, 168)

    // Same width observed again -> no duplicate resize RPC.
    roCallback?.()
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.cell_resize).toHaveBeenCalledTimes(1)

    // Estimate helper clamps width into 10..=400 and falls back to 100 on non-positive width.
    expect(estimateCellCols(0)).toBe(100)
    expect(estimateCellCols(40)).toBe(10)
    expect(estimateCellCols(768)).toBeGreaterThan(100)
    expect(estimateCellCols(1229)).toBeGreaterThan(150)
    expect(estimateCellCols(99999)).toBe(400)

    mounted.unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('CELLHIST: a cell terminal (inside a note editor) has no live region; a pty terminal keeps its polite status line', () => {
  expect(renderToStaticMarkup(createElement(Terminal, { source: { kind: 'cell', run: 'run-1' }, label: 'bash' }))).not.toContain('aria-live')
  expect(renderToStaticMarkup(createElement(Terminal, { source: { kind: 'pty', session: 's', job: 'j' }, label: 'sh' }))).toContain('aria-live="polite"')
  expect(renderToStaticMarkup(createElement(Terminal, { session: 's', job: 'j', label: 'sh' }))).toContain('aria-live="polite"')
})

test('183 §4.3: an attach refused -32014 RunsElsewhere names the owner, sends nothing and raises no error (pty and cell)', async () => {
  for (const src of [{ kind: 'cell', run: 'r' } as const, { kind: 'pty', session: 's', job: 'j' } as const]) {
    client.stream.mockImplementationOnce(async () => {
      throw new RpcError(-32014, 'runs elsewhere', { RunsElsewhere: { owner: 'box' } })
    })
    const term = fakeTerm()
    const where = vi.fn()
    const wire = attachSource(src, term as unknown as Term, api, client, () => {}, where)
    await flush()
    wire.send('x')
    await flush()
    expect(where).toHaveBeenCalledWith('box')
    expect(wire.ended()).toBe(true)
    wire.dispose() // the failed attach left nothing to detach
    await flush()
  }
  expect(api.cell_input).not.toHaveBeenCalled()
  expect(api.pty_input).not.toHaveBeenCalled()
})

test('PoppedTerminal renders a closeable header in-page (iPhone) and omits it in a popped OS window', () => {
  popped.mockReturnValue(false)
  const inPage = renderToStaticMarkup(createElement(PoppedTerminal, { session: 's1', job: 'j1' }))
  expect(inPage).toContain('data-terminal-header=""')
  expect(inPage).toContain('aria-label="Close terminal"')
  expect(inPage).toContain('Terminal · j1')

  popped.mockReturnValue(true)
  const inWindow = renderToStaticMarkup(createElement(PoppedTerminal, { session: 's1', job: 'j1' }))
  expect(inWindow).not.toContain('data-terminal-header')
  expect(inWindow).not.toContain('aria-label="Close terminal"')
})

test('pty terminal decouples xterm host from intrinsic size (min-w-0 + absolute inset-1) and refits after a reset replay', async () => {
  const html = renderToStaticMarkup(createElement(Terminal, { session: 's1', job: 'j1', label: 'sh' }))
  expect(html).toContain('min-w-0')
  expect(html).toContain('absolute inset-1 overflow-hidden')

  const term = fakeTerm()
  term.write.mockImplementation((_data: unknown, cb?: () => void) => cb?.())
  const onReset = vi.fn()
  attachSource({ kind: 'pty', session: 's1', job: 'j1' }, term as unknown as Term, api, client, () => {}, undefined, onReset)
  onItem()({ type: 'reset', data: btoa('hi'), rows: 40, cols: 120 })
  expect(term.resize).toHaveBeenCalledWith(120, 40)
  expect(onReset).toHaveBeenCalledTimes(1)
})

test('setPopoutMark / clearPopoutMark toggle localStorage cleanly', () => {
  const store = new Map<string, string>()
  const prev = globalThis.localStorage
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    },
  })
  try {
    setPopoutMark({ session: 's1', job: 'j1' })
    expect(store.get('pty-popout:s1/j1')).toBe('1')
    clearPopoutMark({ session: 's1', job: 'j1' })
    expect(store.has('pty-popout:s1/j1')).toBe(false)
  } finally {
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: prev })
  }
})

test('a standalone shell source uses subscribe_shell and shell_input, never pty_input, and reports disconnected drops', async () => {
  const term = fakeTerm()
  const onExit = vi.fn()
  const onDisconnect = vi.fn()
  const wire = attachSource(
    { kind: 'shell', shell: 'main', engine: 'node-1' },
    term as unknown as Term,
    api,
    client,
    onExit,
    undefined,
    undefined,
    onDisconnect,
  )
  expect(client.stream).toHaveBeenCalledTimes(1)
  expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_shell', ['main', 30, 100, 'node-1'], 'unsubscribe_shell'])

  term.data!('ls\r')
  await flush()
  expect(api.shell_input).toHaveBeenCalledWith('main', 'ls\r', null, 'node-1')
  expect(api.pty_input).not.toHaveBeenCalled()
  expect(api.cell_input).not.toHaveBeenCalled()

  const emit = client.stream.mock.calls[0]![3] as (c: PtyChunk | { type: 'disconnected'; reason: string }) => void
  emit({ type: 'disconnected', reason: 'connection to node lost' })
  expect(onDisconnect).toHaveBeenCalledWith('connection to node lost')
  expect(wire.ended()).toBe(true)

  // Nothing sent after disconnect.
  term.data!('ignored')
  await flush()
  expect(api.shell_input).toHaveBeenCalledTimes(1)

  wire.dispose()
  await flush()
  expect(unsub).toHaveBeenCalledTimes(1)
})

test('hidden or inert host (Trellis inactive pane) sends no resize RPCs', async () => {
  vi.useFakeTimers()
  try {
    // 1. Inert host with non-zero layout box (how Trellis hides inactive panes).
    const mounted = mountTerminal({ source: { kind: 'shell', shell: 'sh-1', engine: 'eng-1' }, label: 'sh' }, { inert: true })
    expect(isVisibleHost(mounted.hostEl as unknown as HTMLElement)).toBe(false)
    xtermSpies.proposed = { cols: 190, rows: 50 }
    roCallback?.()
    for (const fn of rafQueue.splice(0)) fn()
    xtermSpies.lastTerm!.triggerResize(190, 50)
    await vi.advanceTimersByTimeAsync(150)
    expect(api.shell_resize).not.toHaveBeenCalled()
    expect(api.pty_resize).not.toHaveBeenCalled()

    // 2. Host becomes visible, schedules a debounced resize, then becomes visibility:hidden before REFIT_MS fires.
    mounted.setInert(false)
    expect(isVisibleHost(mounted.hostEl as unknown as HTMLElement)).toBe(true)
    xtermSpies.lastTerm!.triggerResize(140, 40)
    mockComputedStyle.visibility = 'hidden'
    expect(isVisibleHost(mounted.hostEl as unknown as HTMLElement)).toBe(false)
    await vi.advanceTimersByTimeAsync(150)
    expect(api.shell_resize).not.toHaveBeenCalled()

    // 3. display:none and document.visibilityState==='hidden' are also non-visible.
    mockComputedStyle.visibility = 'visible'
    mockComputedStyle.display = 'none'
    expect(isVisibleHost(mounted.hostEl as unknown as HTMLElement)).toBe(false)
    mockComputedStyle.display = 'block'
    mockDocVisibilityState = 'hidden'
    expect(isVisibleHost(mounted.hostEl as unknown as HTMLElement)).toBe(false)

    mounted.unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('reset chunk does not echo server size back as resize RPC, and pushes immediately only when fitted dims differ', async () => {
  vi.useFakeTimers()
  try {
    xtermSpies.proposed = { cols: 100, rows: 30 }
    const mounted = mountTerminal({ session: 's1', job: 'j1', label: 'sh' })
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.pty_resize).not.toHaveBeenCalled()

    // Server sends reset at 190x40 while our fitted box is 100x30:
    // - applyingReset suppresses echoing (40, 190) back
    // - post-reset fit immediately resizes xterm to 100x30 and pushes (30, 100) right away (without waiting REFIT_MS).
    onItem()({ type: 'reset', data: btoa('prompt'), rows: 40, cols: 190 })
    expect(api.pty_resize).toHaveBeenCalledTimes(1)
    expect(api.pty_resize).toHaveBeenCalledWith('s1', 'j1', 30, 100)
    await vi.advanceTimersByTimeAsync(150)
    expect(api.pty_resize).toHaveBeenCalledTimes(1)

    // Server sends reset matching our fitted box (30, 100): no resize RPC echoed at all.
    api.pty_resize.mockClear()
    onItem()({ type: 'reset', data: btoa('prompt'), rows: 30, cols: 100 })
    await vi.advanceTimersByTimeAsync(150)
    expect(api.pty_resize).not.toHaveBeenCalled()

    mounted.unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('focus, visibilitychange to visible, textarea focus, and pointerdown re-send size even when local size is unchanged, and clean up on unmount', async () => {
  vi.useFakeTimers()
  try {
    xtermSpies.proposed = { cols: 90, rows: 28 }
    const mounted = mountTerminal({ source: { kind: 'shell', shell: 'sh-focus', engine: 'eng-1' }, label: 'sh' })
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.shell_resize).not.toHaveBeenCalled()

    // 1. window focus pushes size even though local xterm size is unchanged (90x28).
    for (const cb of [...(windowListeners.get('focus') ?? [])]) cb()
    expect(api.shell_resize).toHaveBeenCalledTimes(1)
    expect(api.shell_resize).toHaveBeenLastCalledWith('sh-focus', 28, 90, 'eng-1')

    // 2. document visibilitychange to hidden does nothing; to visible pushes size.
    mockDocVisibilityState = 'hidden'
    for (const cb of [...(documentListeners.get('visibilitychange') ?? [])]) cb()
    expect(api.shell_resize).toHaveBeenCalledTimes(1)
    mockDocVisibilityState = 'visible'
    for (const cb of [...(documentListeners.get('visibilitychange') ?? [])]) cb()
    expect(api.shell_resize).toHaveBeenCalledTimes(2)

    // 3. textarea focus pushes size.
    xtermSpies.lastTerm!.textarea.dispatch('focus')
    expect(api.shell_resize).toHaveBeenCalledTimes(3)

    // 4. pointerdown inside host pushes size.
    mounted.dispatchHost('pointerdown')
    expect(api.shell_resize).toHaveBeenCalledTimes(4)

    // Listeners are cleaned up on unmount.
    mounted.unmount()
    expect(windowListeners.get('focus')?.size ?? 0).toBe(0)
    expect(documentListeners.get('visibilitychange')?.size ?? 0).toBe(0)
    expect(mounted.hostListenerCount('pointerdown')).toBe(0)
    expect(xtermSpies.lastTerm!.textarea.listenerCount('focus')).toBe(0)
  } finally {
    vi.useRealTimers()
  }
})

test('unmeasured or hidden mount passes null rows/cols to subscribe_pty and subscribe_shell, and first visible fit sends real size', async () => {
  vi.useFakeTimers()
  try {
    // subscribe_pty with 0x0 unmeasured host
    const ptyMounted = mountTerminal({ session: 's1', job: 'j1', label: 'sh' }, { clientWidth: 0, clientHeight: 0 })
    expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_pty', ['s1', 'j1', null, null], 'unsubscribe_pty'])
    ptyMounted.hostEl.clientWidth = 800
    ptyMounted.hostEl.clientHeight = 600
    xtermSpies.proposed = { cols: 100, rows: 30 }
    roCallback?.()
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.pty_resize).toHaveBeenCalledWith('s1', 'j1', 30, 100)
    ptyMounted.unmount()

    // subscribe_shell with inert host
    client.stream.mockClear()
    api.shell_resize.mockClear()
    const shellMounted = mountTerminal({ source: { kind: 'shell', shell: 'sh-1', engine: 'eng-1' }, label: 'sh' }, { inert: true })
    expect(client.stream.mock.calls[0]!.slice(0, 3)).toEqual(['subscribe_shell', ['sh-1', null, null, 'eng-1'], 'unsubscribe_shell'])
    shellMounted.setInert(false)
    xtermSpies.proposed = { cols: 88, rows: 26 }
    roCallback?.()
    for (const fn of rafQueue.splice(0)) fn()
    await vi.advanceTimersByTimeAsync(100)
    expect(api.shell_resize).toHaveBeenCalledWith('sh-1', 26, 88, 'eng-1')
    shellMounted.unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('XTERM_THEME defines all 16 ANSI colours with lifted blacks, cursorAccent, minimumContrastRatio>=4.5, and wrapper color', () => {
  const ansiKeys = [
    'black',
    'red',
    'green',
    'yellow',
    'blue',
    'magenta',
    'cyan',
    'white',
    'brightBlack',
    'brightRed',
    'brightGreen',
    'brightYellow',
    'brightBlue',
    'brightMagenta',
    'brightCyan',
    'brightWhite',
  ] as const
  for (const k of ansiKeys) {
    expect(XTERM_THEME[k]).toMatch(/^#[0-9a-f]{6}$/i)
  }
  expect(XTERM_THEME.black.toLowerCase()).not.toBe('#000000')
  expect(XTERM_THEME.brightBlack.toLowerCase()).not.toBe('#000000')
  expect(XTERM_THEME.cursorAccent).toBe('#12100e')
  expect(XTERM_THEME.background).toBe('#12100e')
  expect(XTERM_THEME.foreground).toBe('#e8dcc8')

  const mounted = mountTerminal({ session: 's1', job: 'j1', label: 'sh' })
  const ctorOpts = xtermSpies.constructed.mock.calls[0]?.[0] as {
    theme?: typeof XTERM_THEME
    minimumContrastRatio?: number
  }
  expect(ctorOpts.theme).toEqual(XTERM_THEME)
  expect(ctorOpts.minimumContrastRatio).toBeGreaterThanOrEqual(4.5)
  expect(mounted.html()).toContain('color:#e8dcc8')
  mounted.unmount()
})

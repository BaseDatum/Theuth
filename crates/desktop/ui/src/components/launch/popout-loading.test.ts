import '../settings/test-dom'
import { readFileSync } from 'node:fs'
import { act, createElement as h, Suspense, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { INITIAL } from '@/lib/link-status'
import type { PopoutTarget } from '@/lib/popout'
import { LOCAL, type Engine, useEngines } from '@/link/engines'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { EngineProvider, scope } from '@/store/engine-scope'
import {
  POPOUT_CONNECT_TIMEOUT_MS,
  POPOUT_LOAD_TIMEOUT_MS,
  popoutLoadingView,
  popoutSubject,
} from './popout-loading'
import {
  PopoutConnectScreen,
  PopoutErrorBoundary,
  PopoutLoadingPhase,
} from './PopoutLoadingScreen'

const DIAGRAM: PopoutTarget = {
  kind: 'tile',
  tile: 'diagram',
  session: 's1',
  props: { svg: '<svg/>', name: 'flow', label: 'Flow' },
}

const ARTIFACT: PopoutTarget = { kind: 'artifact', callId: 'call_1' }

const SPINNER = 'lucide-loader-circle'
const CHECK = 'lucide-circle-check'
const DANGER = 'lucide-circle-x'

let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null

beforeEach(() => {
  useEngines.setState({ engines: [], active: LOCAL, presence: {}, link: {}, hydrated: true })
  scope(LOCAL).connection.setState({
    state: 'connecting',
    client: null,
    api: null,
    info: null,
    error: undefined,
    outage: false,
    retryAt: null,
    attempt: 0,
  })
})

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount())
    root = null
  }
  host?.remove()
  host = null
  vi.useRealTimers()
  vi.restoreAllMocks()
})

async function mount(node: React.ReactNode): Promise<HTMLDivElement> {
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(node))
  return host
}

// ----------------------------------------------------------------------------------------------- pure state model

test('popoutSubject names diagrams, artifacts, tiles, and pages clearly', () => {
  expect(popoutSubject(DIAGRAM)).toBe('diagram')
  expect(popoutSubject(ARTIFACT)).toBe('artifact')
  expect(popoutSubject({ kind: 'tile', tile: 'whiteboard', session: 's1', props: {} })).toBe('whiteboard')
  expect(popoutSubject({ kind: 'codemap', session: 's1', root: '/repo' })).toBe('CodeMap')
  expect(popoutSubject({ kind: 'note', doc: 'n1' })).toBe('note')
  expect(popoutSubject({ kind: 'deck', deck: 'd1' })).toBe('deck')
  expect(popoutSubject({ kind: 'page', path: '/costs' })).toBe('Costs')
  expect(popoutSubject(null)).toBe('window')
})

test('popoutLoadingView transitions connecting -> loading -> error/timeout cleanly', () => {
  const connecting = popoutLoadingView({ phase: 'connecting', target: DIAGRAM, state: 'connecting' })
  expect(connecting.title).toBe('Opening diagram')
  expect(connecting.failed).toBe(false)
  expect(connecting.retry).toBe(false)
  expect(connecting.steps).toEqual([
    { id: 'connect', label: 'Connecting to theuth…', status: 'active', detail: undefined },
    { id: 'load', label: 'Loading diagram…', status: 'pending' },
  ])

  const loading = popoutLoadingView({ phase: 'loading', target: DIAGRAM })
  expect(loading.title).toBe('Opening diagram')
  expect(loading.failed).toBe(false)
  expect(loading.retry).toBe(false)
  expect(loading.steps).toEqual([
    { id: 'connect', label: 'Connected to theuth', status: 'done' },
    { id: 'load', label: 'Loading diagram…', status: 'active', detail: undefined },
  ])

  const connectErr = popoutLoadingView({ phase: 'connecting', target: DIAGRAM, error: 'WebSocket refused' })
  expect(connectErr.title).toBe('Could not open diagram')
  expect(connectErr.failed).toBe(true)
  expect(connectErr.retry).toBe(true)
  expect(connectErr.steps[0]).toMatchObject({ id: 'connect', status: 'failed', detail: 'WebSocket refused' })
  expect(connectErr.steps[1]).toMatchObject({ id: 'load', status: 'pending' })

  const loadErr = popoutLoadingView({ phase: 'loading', target: ARTIFACT, subject: 'diagram', error: 'Could not load arch.mmd' })
  expect(loadErr.title).toBe('Could not open diagram')
  expect(loadErr.failed).toBe(true)
  expect(loadErr.retry).toBe(true)
  expect(loadErr.steps[0]).toMatchObject({ id: 'connect', status: 'done' })
  expect(loadErr.steps[1]).toMatchObject({ id: 'load', status: 'failed', detail: 'Could not load arch.mmd' })

  const connectTimeout = popoutLoadingView({ phase: 'connecting', target: DIAGRAM, timedOut: true })
  expect(connectTimeout.failed).toBe(true)
  expect(connectTimeout.retry).toBe(true)
  expect(connectTimeout.steps[0]!.detail).toContain('Timed out connecting to theuth')

  const loadTimeout = popoutLoadingView({ phase: 'loading', target: DIAGRAM, timedOut: true })
  expect(loadTimeout.failed).toBe(true)
  expect(loadTimeout.retry).toBe(true)
  expect(loadTimeout.steps[1]!.detail).toContain('Timed out loading diagram')
})

// --------------------------------------------------------------------------------------- DOM: connecting -> ready / error

test('PopoutConnectScreen: shows startup LaunchCard while connecting, transitions to ready content when connected', async () => {
  const onRetry = vi.fn()
  const onClose = vi.fn()

  function Harness({ ready }: { ready: boolean }) {
    return h(EngineProvider, {
      engine: LOCAL,
      children: ready
        ? h('div', { 'data-ready': 'diagram' }, 'Rendered SVG')
        : h(PopoutConnectScreen, { engine: LOCAL, target: DIAGRAM, onRetry, onClose }),
    })
  }

  const el = await mount(h(Harness, { ready: false }))
  expect(el.textContent).toContain('Opening diagram')
  expect(el.textContent).toContain('Connecting to theuth…')
  expect(el.textContent).toContain('Loading diagram…')
  expect(el.innerHTML).toContain(SPINNER)
  expect(el.textContent).toContain('Close window')
  expect(el.textContent).not.toContain('Quit')
  expect(el.textContent).not.toContain('Retry')

  // Connected -> ready content replaces the loading card.
  await act(async () => {
    scope(LOCAL).connection.setState({ state: 'open', info: {} as Info })
    root!.render(h(Harness, { ready: true }))
  })
  expect(el.querySelector('[data-ready="diagram"]')?.textContent).toBe('Rendered SVG')
  expect(el.querySelector('[data-popout-loading]')).toBeNull()
})

test('PopoutConnectScreen: connection failure shows danger LaunchCard with Retry and Close window', async () => {
  const onRetry = vi.fn()
  const onClose = vi.fn()
  scope(LOCAL).connection.setState({ state: 'reconnecting', error: 'connect failed' })

  const el = await mount(
    h(EngineProvider, {
      engine: LOCAL,
      children: h(PopoutConnectScreen, { engine: LOCAL, target: DIAGRAM, onRetry, onClose }),
    }),
  )

  expect(el.textContent).toContain('Could not open diagram')
  expect(el.textContent).toContain('connect failed')
  expect(el.innerHTML).toContain(DANGER)
  expect(el.innerHTML).not.toContain(SPINNER)

  const buttons = [...el.querySelectorAll('button')]
  const retryBtn = buttons.find((b) => b.textContent === 'Retry')
  const closeBtn = buttons.find((b) => b.textContent === 'Close window')
  expect(retryBtn).toBeDefined()
  expect(closeBtn).toBeDefined()

  await act(async () => retryBtn!.click())
  expect(onRetry).toHaveBeenCalledTimes(1)
  await act(async () => closeBtn!.click())
  expect(onClose).toHaveBeenCalledTimes(1)
})

test('PopoutConnectScreen: connection timeout surfaces error with Retry and resets when retried', async () => {
  vi.useFakeTimers()
  const onRetry = vi.fn()
  const el = await mount(
    h(EngineProvider, {
      engine: LOCAL,
      children: h(PopoutConnectScreen, { engine: LOCAL, target: DIAGRAM, onRetry, onClose() {} }),
    }),
  )

  expect(el.textContent).toContain('Opening diagram')
  expect(el.innerHTML).toContain(SPINNER)

  await act(async () => {
    vi.advanceTimersByTime(POPOUT_CONNECT_TIMEOUT_MS)
  })
  expect(el.textContent).toContain('Could not open diagram')
  expect(el.textContent).toContain('Timed out connecting to theuth')
  expect(el.innerHTML).toContain(DANGER)

  const retryBtn = [...el.querySelectorAll('button')].find((b) => b.textContent === 'Retry')
  expect(retryBtn).toBeDefined()
  await act(async () => retryBtn!.click())
  expect(onRetry).toHaveBeenCalledTimes(1)
  expect(el.textContent).toContain('Opening diagram')
  expect(el.innerHTML).toContain(SPINNER)
})

test('PopoutConnectScreen: remote paired engine shows its name and structured link failure', async () => {
  const studio: Engine = {
    id: 'node-studio',
    name: 'studio',
    relayHost: 'relay.example',
    secure: true,
    pairedAt: 1,
    lastSeen: 0,
    order: 0,
    kind: 'engine',
  }
  useEngines.setState({
    engines: [studio],
    active: studio.id,
    link: { [studio.id]: { ...INITIAL, phase: 'connecting', attempts: 3, sticky: 'stale-pairing' } },
    hydrated: true,
  })
  scope(studio.id).connection.setState({ state: 'connecting', info: null, error: undefined })

  const el = await mount(
    h(EngineProvider, {
      engine: studio.id,
      children: h(PopoutConnectScreen, { engine: studio.id, target: DIAGRAM, onRetry() {}, onClose() {} }),
    }),
  )

  expect(el.textContent).toContain('Could not open diagram')
  expect(el.textContent).toContain('Connecting to studio')
  expect(el.textContent).toContain('This pairing no longer matches an engine on the relay')
})

// --------------------------------------------------------------------------------------- DOM: loading -> ready / error

test('PopoutLoadingPhase: loading -> ready via Suspense and timeout -> Retry', async () => {
  vi.useFakeTimers()
  const onRetry = vi.fn()
  let resolveChunk!: () => void
  let done = false
  const pending = new Promise<void>((r) => {
    resolveChunk = () => {
      done = true
      r()
    }
  })

  function LazyDiagram() {
    if (!done) throw pending
    return h('div', { 'data-diagram': 'ok' }, 'Diagram ready')
  }

  const el = await mount(
    h(
      Suspense,
      { fallback: h(PopoutLoadingPhase, { target: DIAGRAM, onRetry, onClose() {} }) },
      h(LazyDiagram),
    ),
  )

  // Loading state: step 1 done (check), step 2 active (spinner).
  expect(el.textContent).toContain('Opening diagram')
  expect(el.textContent).toContain('Connected to theuth')
  expect(el.textContent).toContain('Loading diagram…')
  expect(el.innerHTML).toContain(CHECK)
  expect(el.innerHTML).toContain(SPINNER)

  // Timeout during slow content load shows error + Retry.
  await act(async () => {
    vi.advanceTimersByTime(POPOUT_LOAD_TIMEOUT_MS)
  })
  expect(el.textContent).toContain('Could not open diagram')
  expect(el.textContent).toContain('Timed out loading diagram')
  const retryBtn = [...el.querySelectorAll('button')].find((b) => b.textContent === 'Retry')
  expect(retryBtn).toBeDefined()
  await act(async () => retryBtn!.click())
  expect(onRetry).toHaveBeenCalledTimes(1)

  // Resolving the suspended chunk transitions to the ready diagram.
  await act(async () => {
    resolveChunk()
    await pending
  })
  expect(el.querySelector('[data-diagram="ok"]')?.textContent).toBe('Diagram ready')
  expect(el.querySelector('[data-popout-loading]')).toBeNull()
})

test('PopoutErrorBoundary: catches chunk/render failure and recovers on Retry', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {})
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  let broken = true

  function FlakyDiagram() {
    if (broken) throw new Error('Failed to fetch dynamically imported module')
    return h('div', { 'data-diagram': 'recovered' }, 'Recovered diagram')
  }

  function Wrapper() {
    const [, setTick] = useState(0)
    return h(PopoutErrorBoundary, {
      target: DIAGRAM,
      onRetry: () => {
        broken = false
        setTick((n) => n + 1)
      },
      onClose() {},
      children: h(FlakyDiagram),
    })
  }

  const el = await mount(h(Wrapper))
  expect(el.textContent).toContain('Could not open diagram')
  expect(el.textContent).toContain('Failed to fetch dynamically imported module')
  expect(el.innerHTML).toContain(DANGER)

  const retryBtn = [...el.querySelectorAll('button')].find((b) => b.textContent === 'Retry')
  expect(retryBtn).toBeDefined()
  await act(async () => retryBtn!.click())

  expect(el.querySelector('[data-diagram="recovered"]')?.textContent).toBe('Recovered diagram')
  expect(el.querySelector('[data-popout-loading]')).toBeNull()
})

// --------------------------------------------------------------------------------------- pre-JS splash (index.html + theme.js)

test('pre-JS splash in index.html + theme.js activates only for ?window=popout-* and keeps CSP clean (no inline script/style)', () => {
  const html = readFileSync(new URL('../../../index.html', import.meta.url), 'utf8')
  const themeJs = readFileSync(new URL('../../../public/theme.js', import.meta.url), 'utf8')
  // CSP discipline: no inline <style> or inline <script> body in index.html (ignoring HTML comments).
  const uncommented = html.replace(/<!--[\s\S]*?-->/g, '')
  expect(uncommented).not.toMatch(/<style[\s>]/i)
  expect(uncommented).not.toMatch(/<script(?![^>]*\bsrc=)[^>]*>/i)
  expect(html).toContain('class="popout-boot"')
  expect(html).toContain('Connecting to theuth…')

  const runThemeJs = (href: string) => {
    const url = new URL(href, 'http://tauri.localhost')
    const rootEl = { classList: { add: vi.fn() }, dataset: {} as Record<string, string> }
    const titleEl = { textContent: 'Opening window' }
    const loadEl = { textContent: 'Loading…' }
    let onDomReady: (() => void) | undefined
    const fakeDoc = {
      documentElement: rootEl,
      addEventListener: (ev: string, fn: () => void) => {
        if (ev === 'DOMContentLoaded') onDomReady = fn
      },
      getElementById: (id: string) => (id === 'popout-boot-title' ? titleEl : null),
      querySelector: (sel: string) => (sel === '.popout-boot-load' ? loadEl : null),
    }
    const fn = new Function('localStorage', 'matchMedia', 'document', 'location', themeJs)
    fn(
      { getItem: () => null },
      () => ({ matches: false }),
      fakeDoc,
      { search: url.search, pathname: url.pathname },
    )
    onDomReady?.()
    return { dataset: rootEl.dataset, title: titleEl.textContent, load: loadEl.textContent }
  }

  // Main, island, and overlay windows never activate the pop-out splash.
  for (const path of ['/', '/c/abc', '/island', '/overlay']) {
    expect(runThemeJs(path).dataset.popoutBoot).toBeUndefined()
  }

  // Diagram tile pop-out activates splash immediately with diagram-specific copy.
  const diagram = runThemeJs('/tile/diagram/s1?stash=p12345678&window=popout-tile-diagram-s1-12345678')
  expect(diagram.dataset.popoutBoot).toBe('1')
  expect(diagram.title).toBe('Opening diagram')
  expect(diagram.load).toBe('Loading diagram…')

  // Artifact pop-out activates splash with artifact-specific copy.
  const artifact = runThemeJs('/artifacts/call_1?window=popout-artifact-call_1')
  expect(artifact.dataset.popoutBoot).toBe('1')
  expect(artifact.title).toBe('Opening artifact')
  expect(artifact.load).toBe('Loading artifact…')
})

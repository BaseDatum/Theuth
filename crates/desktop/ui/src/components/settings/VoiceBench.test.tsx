import './test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { type AnyRouter, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { Discovery, DiscoveryDocument } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { VoiceBench } from './VoiceBench'
import { cloudTarget, speedText, type VoiceBenchComponent, type VoiceBenchRun } from './voice-bench'

notifyManager.setScheduler(queueMicrotask)

// Settings › Voice › Test this machine, mounted for real against a mocked engine: `voice_bench_last()` fills the panel on open,
// `voice_bench()` runs only on press.
const engine = vi.hoisted(() => ({
  last: null as unknown,
  bench: undefined as unknown as () => Promise<unknown>,
  lastCalls: 0,
  benchCalls: 0,
}))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    voice_bench_last: async () => (engine.lastCalls++, engine.last),
    voice_bench: async () => (engine.benchCalls++, engine.bench()),
  }),
}))

const comp = (c: Partial<VoiceBenchComponent> & Pick<VoiceBenchComponent, 'id'>): VoiceBenchComponent => ({
  label: c.id,
  tier: 'parakeet-tdt',
  rtf: 0.2,
  ttfaMs: 180,
  verdict: 'fast',
  switch: null,
  ...c,
})
const stored: VoiceBenchRun = {
  atMs: Date.now() - 3 * 60_000,
  machine: { accelerator: 'mlx', label: 'Apple M2 Pro' },
  components: [
    comp({ id: 'tts', tier: 'pocket-tts-en-2026-10', rtf: 0.18, ttfaMs: 120, verdict: 'fast' }),
    comp({ id: 'stt-stream', rtf: 0.71, ttfaMs: 410, verdict: 'ok' }),
    comp({ id: 'stt-utterance', rtf: 0.2, ttfaMs: 250, verdict: 'fast' }),
  ],
  summary: { ok: true, text: 'Speech runs faster than real time on this machine.' },
}
const fresh: VoiceBenchRun = {
  atMs: Date.now(),
  machine: { accelerator: 'cpu', label: 'Intel Core i7 (forced CPU)' },
  components: [
    comp({
      id: 'tts',
      tier: 'pocket-tts-en-2026-10',
      rtf: 2.1,
      ttfaMs: 1900,
      verdict: 'slow',
      switch: { kind: 'cloud', text: 'configure a cloud speech provider in Settings (/settings/dictation)', cloudSettings: '/settings/dictation' },
    }),
    comp({
      id: 'stt-stream',
      rtf: null,
      ttfaMs: null,
      verdict: 'missing',
      detail: 'The streaming model is not installed: expected parakeet-stream at ~/.theuth/models/stt/stream.',
    }),
    comp({
      id: 'stt-utterance',
      rtf: 1.6,
      ttfaMs: 5200,
      verdict: 'slow',
      switch: { kind: 'mlx', text: 'set voice.stt_engine = "mlx"' },
    }),
  ],
  summary: { ok: false, text: 'Speech is slower than real time here; see the suggestions above.' },
}

function discovery(methods: string[]): Discovery {
  const document = {
    openrpc: '1.3.2',
    info: { title: 'theuth', version: '2.33.5' },
    methods: methods.map((name) => ({ name, params: [], result: { schema: {}, 'x-theuth-receiverSchema': {} } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  } as unknown as DiscoveryDocument
  return {
    phase: 'ready',
    capabilities: { serverVersion: '2.33.5', protocolVersion: { major: 1, minor: 0 }, schemaHash: '0'.repeat(64), plugins: [] },
    document,
    unavailable: new Set(),
  }
}

let root: Root | undefined
let host: HTMLElement | undefined
let router: AnyRouter
function makeRouter() {
  const rootRoute = createRootRoute({ component: () => createElement(VoiceBench) })
  const tab = createRoute({ getParentRoute: () => rootRoute, path: '/settings/$tab', component: () => null })
  return createRouter({ routeTree: rootRoute.addChildren([tab]), history: createMemoryHistory({ initialEntries: ['/'] }) })
}
async function mount(methods = ['voice_bench', 'voice_bench_last']) {
  useConnection.setState({ discovery: discovery(methods) })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  router = makeRouter()
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(RouterProvider, { router }))))
  await act(async () => {})
}
beforeEach(() => {
  engine.last = null
  engine.lastCalls = 0
  engine.benchCalls = 0
  engine.bench = async () => fresh
})
afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = host = undefined
})

const button = (re: RegExp) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => re.test(b.textContent ?? ''))
const click = (el: HTMLElement | undefined) => act(async () => void el!.click())
const rows = () => [...document.querySelectorAll<HTMLElement>('tbody[data-component]')]
const row = (id: string) => document.querySelector<HTMLElement>(`tbody[data-component="${id}"]`)!
const text = () => document.body.textContent ?? ''

test('keeps the last run: opening the panel reads the stored run and never runs the benchmark', async () => {
  engine.last = stored
  await mount()
  expect(engine.lastCalls).toBe(1)
  expect(engine.benchCalls).toBe(0)
  expect(text()).toContain('Test this machine')
  expect(text()).toContain('Apple M2 Pro · MLX · Last run 3 min ago')
  expect(document.querySelector('table caption')).not.toBeNull()
  expect(document.querySelectorAll('table th[scope="col"]')).toHaveLength(5)
  expect(rows().map((r) => r.getAttribute('data-component'))).toEqual(['tts', 'stt-stream', 'stt-utterance'])
  expect(row('tts').textContent).toContain('Text to speech')
  expect(row('tts').textContent).toContain('x0.18 real time')
  expect(row('tts').textContent).toContain('120 ms')
  expect(row('tts').textContent).toContain('Fast')
  expect(row('stt-stream').textContent).toContain('OK')
  expect(text()).toContain('Speech runs faster than real time on this machine.')
  expect(button(/Run again/)).toBeDefined()
  expect(button(/Run test/)).toBeUndefined()
})

test('Run test calls voice_bench once, shows the measuring state while it runs, then the fresh result replaces the stored one', async () => {
  engine.last = stored
  const { promise, resolve: finish } = Promise.withResolvers<unknown>()
  engine.bench = () => promise
  await mount()
  await click(button(/Run again/))
  expect(engine.benchCalls).toBe(1)
  const busy = button(/Measuring/)!
  expect(busy.disabled).toBe(true)
  expect(busy.getAttribute('aria-busy')).toBe('true')
  expect(text()).toContain('Text to speech')
  expect(text()).toContain('Streaming speech recognition')
  expect(text()).toContain('Whole-utterance speech recognition')
  expect(document.querySelectorAll('li')).toHaveLength(3)
  expect(text()).toContain('measuring…')
  expect(document.querySelector('table')).toBeNull()
  await act(async () => finish(fresh))
  expect(engine.benchCalls).toBe(1)
  expect(text()).toContain('Intel Core i7 (forced CPU) · CPU')
  expect(text()).not.toContain('Apple M2 Pro')
  expect(text()).toContain('Speech is slower than real time here')
  expect(document.querySelector('[role="status"]')!.textContent).toContain('Test finished. Speech is slower than real time here')
  expect(engine.lastCalls).toBe(1)
})

test('a slow component on CPU names the switch with a link to the cloud settings route; an MLX switch shows its config key', async () => {
  await mount()
  await click(button(/Run test/))
  const tts = row('tts')
  expect(tts.textContent).toContain('2.1x too slow')
  expect(tts.textContent).toContain('Slow')
  expect(tts.textContent).toContain('configure a cloud speech provider in Settings (/settings/dictation)')
  const cloud = [...tts.querySelectorAll('a')].find((a) => a.textContent === 'Open cloud settings')!
  expect(cloud.getAttribute('href')).toBe('/settings/dictation')
  await click(cloud as unknown as HTMLElement)
  expect(router.state.location.pathname).toBe('/settings/dictation')
  const utterance = row('stt-utterance')
  expect(utterance.textContent).toContain('set voice.stt_engine = "mlx"')
  expect(utterance.textContent).toContain('Switch to MLX')
  expect([...utterance.querySelectorAll('a')].map((a) => a.getAttribute('href'))).toEqual(['/settings/dictation'])
})

test('a smaller-tier switch names its tier in the bold lead; without a tier it shows the engine text alone', async () => {
  const text = 'set voice.dictation_model_dir = "small"'
  const slow = (tier?: string) => ({ ...stored, components: [comp({ id: 'stt-utterance', rtf: 1.6, ttfaMs: 5200, verdict: 'slow', switch: { kind: 'smaller-tier', text, ...(tier ? { tier } : {}) } })] })
  engine.last = slow('small')
  await mount()
  const lead = row('stt-utterance').querySelector('strong')!
  expect(lead.textContent).toContain('Use a smaller tier')
  expect(lead.querySelector('code')!.textContent).toBe('small')
  expect(row('stt-utterance').textContent).toContain(text)
  act(() => root?.unmount())
  host?.remove()
  engine.last = slow()
  await mount()
  const bare = row('stt-utterance')
  expect(bare.querySelector('strong')!.textContent).toContain('Use a smaller tier')
  expect(bare.querySelector('strong code')).toBeNull()
  expect(bare.textContent).toContain(text)
  expect(bare.textContent).not.toContain('undefined')
})

test('a missing component shows what and where, and no numbers', async () => {
  await mount()
  await click(button(/Run test/))
  const missing = row('stt-stream')
  expect(missing.textContent).toContain('Missing')
  expect(missing.textContent).toContain('expected parakeet-stream at ~/.theuth/models/stt/stream')
  expect(missing.textContent).not.toMatch(/real time|too slow|\d ms/)
  expect(missing.textContent?.match(/—/g)).toHaveLength(2)
})

test('an error from voice_bench shows inline with a Retry that runs it again', async () => {
  engine.last = stored
  engine.bench = async () => {
    throw new Error('stt model crashed')
  }
  await mount()
  await click(button(/Run again/))
  const alert = document.querySelector('[role="alert"]')!
  expect(alert.textContent).toContain('stt model crashed')
  expect(document.querySelector('[role="status"]')!.textContent).toContain('The test failed: stt model crashed')
  // The stored run stays visible under the error.
  expect(text()).toContain('Apple M2 Pro')
  engine.bench = async () => fresh
  await click(button(/^Retry$/))
  expect(engine.benchCalls).toBe(2)
  expect(document.querySelector('[role="alert"]')).toBeNull()
  expect(text()).toContain('Intel Core i7 (forced CPU)')
})

test('an engine without voice_bench and voice_bench_last shows no panel and calls nothing', async () => {
  await mount(['voice_bench_last'])
  expect(text()).not.toContain('Test this machine')
  expect(document.querySelector('button')).toBeNull()
  expect(engine.lastCalls).toBe(0)
  expect(engine.benchCalls).toBe(0)
})

test('with no stored run the panel is the explainer and the button only', async () => {
  await mount()
  expect(engine.lastCalls).toBe(1)
  expect(text()).toContain('Measures how fast speech runs on this computer. Runs only when you press the button; takes up to a minute and a half.')
  expect(button(/Run test/)).toBeDefined()
  expect(button(/Run again/)).toBeUndefined()
  expect(document.querySelector('table')).toBeNull()
  expect(document.querySelectorAll('li')).toHaveLength(0)
  expect(engine.benchCalls).toBe(0)
})

test('speed and cloud-route helpers', () => {
  expect(speedText(0.42)).toBe('x0.42 real time')
  expect(speedText(2.14)).toBe('2.1x too slow')
  expect(speedText(null)).toBe('—')
  expect(cloudTarget('/settings/dictation')).toEqual({ tab: 'dictation' })
  expect(cloudTarget('/settings/dictation?focus=cloud#audio-enhancements')).toEqual({ tab: 'dictation', focus: 'cloud', hash: 'audio-enhancements' })
  expect(cloudTarget('https://evil.example/x')).toEqual({ tab: 'voice' })
  expect(cloudTarget('/settings/not-a-tab')).toEqual({ tab: 'voice' })
  expect(cloudTarget(undefined)).toEqual({ tab: 'voice' })
})

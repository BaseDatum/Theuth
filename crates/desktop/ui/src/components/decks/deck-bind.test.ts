import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const themeState = vi.hoisted(() => ({ dark: false }))
const mermaidCalls = vi.hoisted(() => [] as string[])
vi.mock('@/components/apps/theme', () => ({
  useDark: () => themeState.dark,
}))

vi.mock('@/components/chat/Mermaid', () => ({
  MermaidFence: ({ code }: { code: string }) => {
    mermaidCalls.push(code)
    return h('div', { 'data-mock-mermaid': 'true' }, code)
  },
}))

vi.mock('@/lib/tauri', () => ({
  isTauri: () => false,
}))

vi.mock('@/lib/pages', () => ({
  pagePut: vi.fn(async () => 'theuth-page://deck/test'),
  pageDrop: vi.fn(async () => {}),
}))

import type { DeckInteractContextValue } from '@/components/chat/surface/deck-context'
import { parseSpec } from '@/components/chat/surface/parse'
import { applyDeckBindings, computeSectionBindReport, resolveBindPath } from './deck-bind'
import {
  buildDeckHtmlDocument,
  clampDeckHtmlHeight,
  DECK_BRIDGE_CHANNEL,
  DECK_HTML_MAX_HEIGHT,
  DECK_HTML_MIN_HEIGHT,
  DECK_HTML_THEME_VARS,
} from './deck-html-bridge'
import { DeckHtmlSection } from './DeckHtmlSection'
import { DeckNoteSection } from './deck-markdown'
import { analyzeDeckOpenUISource } from './deck-openui-provider'
import { DeckOpenUISection } from './DeckOpenUISection'
import { DeckSurfaceSection } from './DeckSurfaceSection'
import type { DeckRuntimeStatus, DeckSection } from './types'

const dummyInteractCtx: DeckInteractContextValue = {
  deckId: 'deck-bind-test',
  scriptRev: 1,
  runtimeState: 'streaming',
  stale: false,
  busy: false,
  pinned: false,
  lastResult: null,
  invokeAction: vi.fn(async () => null),
  controlRuntime: vi.fn(async () => {}),
}

function makeSection(overrides: Partial<DeckSection>): DeckSection {
  return {
    id: 'sec-1',
    alias: 's1',
    kind: 'json_render',
    title: 'KPIs',
    content: '{}',
    col_span: 6,
    data_key: null,
    archived: false,
    rev: 1,
    rank: 1,
    created_at: 1000,
    created_by: 'owner',
    updated_at: 1000,
    updated_by: 'owner',
    ...overrides,
  }
}

async function flushRender(ticks = 5) {
  for (let i = 0; i < ticks; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 15))
    })
  }
}

describe('applyDeckBindings (json_render contract)', () => {
  it('resolves dot paths and array indices while blocking prototype keys', () => {
    const frame = { raw: { daily: [{ name: 'Mon', v: 10 }] } }
    expect(resolveBindPath(frame, '')).toEqual({ hasFrame: true, found: true, value: frame })
    expect(resolveBindPath(frame, 'raw.daily.0.name')).toEqual({
      hasFrame: true,
      found: true,
      value: 'Mon',
    })
    expect(resolveBindPath(frame, 'raw.missing')).toEqual({
      hasFrame: true,
      found: false,
      value: undefined,
    })
    expect(resolveBindPath(frame, '__proto__.polluted')).toEqual({
      hasFrame: true,
      found: false,
      value: undefined,
    })
    expect(resolveBindPath(null, 'kpis')).toEqual({
      hasFrame: false,
      found: false,
      value: undefined,
    })
  })

  it('replaces the authored spec when data_key points to a full json-render spec', () => {
    const authored = {
      root: 'placeholder',
      elements: { placeholder: { type: 'Text', props: { text: 'Waiting…' } } },
    }
    const replacementSpec = {
      root: 'live_root',
      elements: {
        live_root: { type: 'Metric', props: { label: 'Revenue', value: '$1.2M', trend: 'up' } },
      },
    }
    const res = applyDeckBindings(authored, { panel: replacementSpec }, 'panel')
    expect(res.replaced).toBe(true)
    expect(res.status).toBe('bound')
    expect(res.spec).toEqual(replacementSpec)
    expect('spec' in parseSpec(JSON.stringify(res.spec))).toBe(true)
  })

  it('resolves element-level bind for objects, arrays (MetricGrid, Table, BarChart, LineChart, Sparkline), scalars, and missing keys', () => {
    const authored = {
      root: 'stack',
      elements: {
        stack: {
          type: 'Stack',
          props: { direction: 'vertical', gap: 'sm' },
          children: ['heading', 'metricObj', 'metricScalar', 'gauge', 'grid', 'tbl', 'barDerived', 'lineSeries', 'spark', 'missingEl'],
        },
        heading: { type: 'Heading', bind: 'meta.title', props: { text: 'Default', level: 2 } },
        metricObj: { type: 'Metric', bind: 'hero', props: { label: 'Default', value: '0' } },
        metricScalar: { type: 'Metric', bind: 'active_users', props: { label: 'Active', value: '0' } },
        gauge: { type: 'Gauge', bind: 'cpu', props: { value: 0, max: 100, label: 'CPU' } },
        grid: { type: 'MetricGrid', bind: 'kpis', props: { items: [] } },
        tbl: { type: 'Table', bind: 'rows', props: { columns: ['Service', 'Latency'], rows: [] } },
        barDerived: { type: 'BarChart', bind: 'daily', props: { title: 'Requests', labels: [], series: [] } },
        lineSeries: {
          type: 'LineChart',
          bind: 'seriesData',
          props: { labels: ['T1', 'T2'], series: [] },
        },
        spark: { type: 'Sparkline', bind: 'trend', props: { values: [], label: 'Trend' } },
        missingEl: { type: 'Text', bind: 'does.not.exist', props: { text: 'Fallback stays' } },
      },
    }

    const frame = {
      slice: {
        meta: { title: 'Live Ops' },
        hero: { label: 'MRR', value: '$42k', trend: 'up' },
        active_users: 128,
        cpu: 74,
        kpis: [
          { label: 'Uptime', value: '99.9%' },
          { label: 'Errors', value: 2 },
        ],
        rows: [
          ['api', 12],
          ['worker', 4],
        ],
        daily: [
          { label: 'Mon', value: 10 },
          { label: 'Tue', value: 25 },
        ],
        seriesData: [{ name: 'p95', values: [12, 18] }],
        trend: [1, 3, 2, 5],
      },
    }

    const res = applyDeckBindings(authored, frame, 'slice')
    expect(res.replaced).toBe(false)
    expect(res.status).toBe('missing_key') // because missingEl path is absent
    expect(res.binds.find((b) => b.element === 'missingEl')?.status).toBe('missing_key')
    expect(res.binds.find((b) => b.element === 'grid')?.status).toBe('bound')

    // Every "bind" key is stripped so the shared json-render validator accepts the spec unchanged!
    const elements = res.spec.elements as Record<string, Record<string, unknown>>
    for (const el of Object.values(elements)) {
      expect('bind' in el).toBe(false)
    }

    expect((elements.heading!.props as Record<string, unknown>).text).toBe('Live Ops')
    expect(elements.metricObj!.props).toEqual({ label: 'MRR', value: '$42k', trend: 'up' })
    expect(elements.metricScalar!.props).toEqual({ label: 'Active', value: '128' })
    expect(elements.gauge!.props).toEqual({ value: 74, max: 100, label: 'CPU' })
    expect((elements.grid!.props as Record<string, unknown>).items).toEqual([
      { label: 'Uptime', value: '99.9%' },
      { label: 'Errors', value: '2' },
    ])
    expect((elements.tbl!.props as Record<string, unknown>).rows).toEqual([
      ['api', '12'],
      ['worker', '4'],
    ])
    expect(elements.barDerived!.props).toEqual({
      title: 'Requests',
      labels: ['Mon', 'Tue'],
      series: [{ name: 'Requests', values: [10, 25] }],
    })
    expect((elements.lineSeries!.props as Record<string, unknown>).series).toEqual([
      { name: 'p95', values: [12, 18] },
    ])
    expect((elements.spark!.props as Record<string, unknown>).values).toEqual([1, 3, 2, 5])
    expect((elements.missingEl!.props as Record<string, unknown>).text).toBe('Fallback stays')

    // Must validate cleanly against the shared json-render parser!
    const parsed = parseSpec(JSON.stringify(res.spec))
    expect('spec' in parsed).toBe(true)
  })

  it('computes client-side bind reports accurately across all section kinds', () => {
    const jr = makeSection({
      kind: 'json_render',
      data_key: 'kpis',
      content: JSON.stringify({
        root: 'm',
        elements: { m: { type: 'Metric', bind: 'cpu', props: { label: 'CPU', value: '0' } } },
      }),
    })
    expect(computeSectionBindReport(jr, null).status).toBe('no_frame')
    expect(computeSectionBindReport(jr, { other: 1 }).status).toBe('missing_key')
    expect(computeSectionBindReport(jr, { kpis: { cpu: '42%' } }).status).toBe('bound')

    const noteStatic = makeSection({ kind: 'note', content: 'Plain static text' })
    expect(computeSectionBindReport(noteStatic, { a: 1 }).status).toBe('static')

    const noteBound = makeSection({ kind: 'note', content: 'Value: {{stats.ok}}' })
    expect(computeSectionBindReport(noteBound, { stats: { ok: 9 } }).status).toBe('bound')
    expect(computeSectionBindReport(noteBound, { stats: {} }).status).toBe('missing_key')

    const openuiBound = makeSection({
      kind: 'openui',
      content: '$deck_data = {}\nroot = Card([TextContent($deck_data.msg)])',
    })
    expect(computeSectionBindReport(openuiBound, null).status).toBe('no_frame')
    expect(computeSectionBindReport(openuiBound, { msg: 'hi' }).status).toBe('bound')
  })
})

describe('DeckSurfaceSection, DeckOpenUISection, DeckNoteSection, DeckHtmlSection live contract', () => {
  let el: HTMLDivElement
  let root: Root

  beforeEach(() => {
    themeState.dark = false
    mermaidCalls.length = 0
    el = document.createElement('div')
    document.body.appendChild(el)
    root = createRoot(el)
  })

  afterEach(() => {
    act(() => root.unmount())
    el.remove()
  })

  it('renders bound json-render elements and surfaces validation errors inline instead of a blank card', () => {
    const validSpec = JSON.stringify({
      root: 'm',
      elements: {
        m: { type: 'Metric', bind: 'revenue', props: { label: 'Revenue', value: '—' } },
      },
    })
    act(() => {
      root.render(
        h(DeckSurfaceSection, {
          sectionId: 'sec-jr',
          template: validSpec,
          data: { revenue: '$88k' },
          context: dummyInteractCtx,
        }),
      )
    })
    expect(el.textContent).toContain('Revenue')
    expect(el.textContent).toContain('$88k')
    expect(el.querySelector('[data-deck-json-render-error]')).toBeNull()

    // Invalid component / prop renders readable inline error alert
    const invalidSpec = JSON.stringify({
      root: 'bad',
      elements: { bad: { type: 'NotAComponent', props: {} } },
    })
    act(() => {
      root.render(
        h(DeckSurfaceSection, {
          sectionId: 'sec-jr',
          template: invalidSpec,
          data: {},
          context: dummyInteractCtx,
        }),
      )
    })
    const errBox = el.querySelector('[data-deck-json-render-error]')
    expect(errBox).not.toBeNull()
    expect(errBox!.textContent).toContain('unknown component')
  })

  it('OpenUI $deck_data and $deck_status validate with explicit declaration and update live', async () => {
    const src = [
      '$deck_data = {}',
      '$deck_status = {}',
      'root = Card([TextContent($deck_data.headline), TextContent($deck_status.state)])',
    ].join('\n')

    const analysis = analyzeDeckOpenUISource(src, 'deck-1', null)
    expect(analysis.ok).toBe(true)

    // Implicit usage without explicit `$deck_data = {}` also validates
    const implicitAnalysis = analyzeDeckOpenUISource(
      'root = Card([TextContent($deck_data.headline)])',
      'deck-1',
      null,
    )
    expect(implicitAnalysis.ok).toBe(true)

    const rt: DeckRuntimeStatus = {
      deck_id: 'deck-1',
      session_id: 's1',
      state: 'streaming',
      run_epoch: 1,
      active_rev: 1,
      pending_rev: null,
      stale: false,
      consecutive_failures: 0,
      step_count: 1,
      checkout_alive: true,
    }

    act(() => {
      root.render(
        h(DeckOpenUISection, {
          deckId: 'deck-1',
          sectionId: 'sec-oui',
          source: src,
          data: { headline: 'Frame One' },
          dataVersion: 1,
          runtime: rt,
          activeScript: null,
          invokeAction: vi.fn(async () => null),
        }),
      )
    })
    await flushRender()
    expect(el.textContent).toContain('Frame One')
    expect(el.textContent).toContain('streaming')

    // Update live frame -> `$deck_data` updates without remounting generation
    act(() => {
      root.render(
        h(DeckOpenUISection, {
          deckId: 'deck-1',
          sectionId: 'sec-oui',
          source: src,
          data: { headline: 'Frame Two' },
          dataVersion: 2,
          runtime: { ...rt, state: 'paused' },
          activeScript: null,
          invokeAction: vi.fn(async () => null),
        }),
      )
    })
    await flushRender()
    expect(el.textContent).toContain('Frame Two')
    expect(el.textContent).toContain('paused')
  })

  it('DeckNoteSection interpolates dot paths before rendering fenced json-render and mermaid blocks', () => {
    const md = [
      '### Summary for {{service.name}}',
      '',
      '```json-render',
      '{"root":"k","elements":{"k":{"type":"Metric","props":{"label":"Service","value":"{{service.uptime}}"}}}}',
      '```',
      '',
      '```mermaid',
      'flowchart LR',
      '  A[{{service.name}}] --> B[OK]',
      '```',
    ].join('\n')

    act(() => {
      root.render(
        h(DeckNoteSection, {
          content: md,
          data: { service: { name: 'Gateway', uptime: '99.98%' } },
        }),
      )
    })

    expect(el.textContent).toContain('Summary for Gateway')
    // json-render fence rendered as real Metric surface with interpolated value
    expect(el.querySelector('[data-streamdown="json-render"]')).not.toBeNull()
    expect(el.textContent).toContain('99.98%')
    // mermaid fence mounted via MermaidFence with interpolated dot-path source!
    expect(el.querySelector('[data-mock-mermaid="true"]')).not.toBeNull()
    expect(mermaidCalls[0]).toContain('A[Gateway] --> B[OK]')
    expect(mermaidCalls[0]).not.toContain('{{service.name}}')
  })

  it('injected window.theuthDeck bridge exposes live data/status getters and working unsubscribe handles', () => {
    const nonce = 'b'.repeat(32)
    const doc = buildDeckHtmlDocument('<div>test</div>', nonce)
    const scriptMatch = /<script>([\s\S]*?)<\/script>/.exec(doc)
    expect(scriptMatch).toBeTruthy()
    const bridgeCode = scriptMatch![1]!

    // Execute the bridge script against an isolated mock window/document
    const winListeners = new Map<string, Array<(ev: unknown) => void>>()
    const postedToParent: unknown[] = []
    const rootStyleProps: Record<string, string> = {}
    const fakeParent = { postMessage: (msg: unknown) => postedToParent.push(msg) }
    const fakeDoc = {
      readyState: 'complete',
      documentElement: {
        dataset: {} as Record<string, string>,
        style: {
          colorScheme: '',
          setProperty: (k: string, v: string) => {
            rootStyleProps[k] = v
          },
        },
        scrollHeight: 240,
      },
      body: { scrollHeight: 240 },
      addEventListener: () => {},
    }
    const fakeWin: Record<string, unknown> = {
      parent: fakeParent,
      requestAnimationFrame: (fn: () => void) => {
        fn()
        return 1
      },
      addEventListener: (type: string, fn: (ev: unknown) => void) => {
        const list = winListeners.get(type) ?? []
        list.push(fn)
        winListeners.set(type, list)
      },
    }

    const runner = new Function('window', 'document', 'console', bridgeCode)
    runner(fakeWin, fakeDoc, { error: () => {} })

    const api = fakeWin.theuthDeck as {
      data: unknown
      status: { state: string; last_frame_at: string | null; error: string | null }
      onData: (fn: (d: unknown) => void) => () => void
      onStatus: (fn: (s: unknown) => void) => () => void
    }
    expect(api).toBeTruthy()
    expect(api.data).toBeNull()
    expect(api.status).toEqual({ state: 'stopped', last_frame_at: null, error: null })

    const emitFromHost = (data: unknown) => {
      for (const fn of winListeners.get('message') ?? []) {
        fn({ source: fakeParent, data })
      }
    }

    // Frame 1 arrives before onData listener -> onData fires immediately with last-good!
    emitFromHost({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'data', payload: { n: 1 } })
    expect(api.data).toEqual({ n: 1 })

    const seenData: unknown[] = []
    const unsubData = api.onData((d) => seenData.push(d))
    expect(seenData).toEqual([{ n: 1 }])

    emitFromHost({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'data', payload: { n: 2 } })
    expect(seenData).toEqual([{ n: 1 }, { n: 2 }])

    // Unsubscribe stops further callbacks
    unsubData()
    emitFromHost({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'data', payload: { n: 3 } })
    expect(seenData).toEqual([{ n: 1 }, { n: 2 }])
    expect(api.data).toEqual({ n: 3 })

    // onStatus fires on status updates and supports unsubscribe
    const seenStatus: unknown[] = []
    const unsubStatus = api.onStatus((s) => seenStatus.push(s))
    emitFromHost({
      channel: DECK_BRIDGE_CHANNEL,
      nonce,
      kind: 'status',
      status: { state: 'live', last_frame_at: '2026-11-30T10:00:00Z', error: null },
    })
    expect(api.status.state).toBe('live')
    expect(seenStatus).toHaveLength(1)
    unsubStatus()
    emitFromHost({
      channel: DECK_BRIDGE_CHANNEL,
      nonce,
      kind: 'status',
      status: { state: 'paused', last_frame_at: '2026-11-30T10:00:05Z', error: null },
    })
    expect(seenStatus).toHaveLength(1)

    // theme_vars updates :root CSS variables live
    emitFromHost({
      channel: DECK_BRIDGE_CHANNEL,
      nonce,
      kind: 'theme_vars',
      vars: { '--background': '#12100e', '--chart-1': '#5b8f8a' },
    })
    expect(rootStyleProps['--background']).toBe('#12100e')
    expect(rootStyleProps['--chart-1']).toBe('#5b8f8a')

    // ready + height were posted to parent
    expect(postedToParent).toContainEqual({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'ready' })
    expect(postedToParent).toContainEqual({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'height', px: 240 })
  })

  it('DeckHtmlSection injects theme CSS vars, window.theuthDeck {data, status, onData->unsub, onStatus->unsub}, honors height cap up to 2000px, and displays guest errors inline', () => {
    expect(DECK_HTML_MIN_HEIGHT).toBe(80)
    expect(DECK_HTML_MAX_HEIGHT).toBe(2000)
    expect(clampDeckHtmlHeight(1800, false)).toBe(1800)
    expect(clampDeckHtmlHeight(3000, false)).toBe(2000)
    expect(clampDeckHtmlHeight(900, false, 480)).toBe(480)

    const doc = buildDeckHtmlDocument('<div>Hi</div>', 'a'.repeat(32), {
      '--background': '#ffffff',
      '--foreground': '#111111',
      '--chart-1': '#3d6b66',
      '--radius': '0.75rem',
    })
    expect(doc).toContain('--background: #ffffff;')
    expect(doc).toContain('--chart-1: #3d6b66;')
    expect(doc).toContain('onStatus')
    expect(doc).toContain('Object.defineProperties(api')

    act(() => {
      root.render(
        h(DeckHtmlSection, {
          sectionId: 'sec-html-live',
          title: 'Live Widget',
          html: '<div id="x">Hi</div>',
          data: { count: 5 },
          status: { state: 'live', last_frame_at: '2026-11-30T10:00:00Z', error: null },
          maxHeight: 500,
        }),
      )
    })

    const iframe = el.querySelector('iframe') as HTMLIFrameElement
    const srcDoc = iframe.getAttribute('srcdoc') ?? ''
    const nonce = /var NONCE = "([0-9a-f]+)"/.exec(srcDoc)![1]!

    // All 17 contract theme CSS variables are present in initial injected <style>
    for (const v of DECK_HTML_THEME_VARS) {
      expect(srcDoc).toContain(`${v}:`)
    }

    const posted: Array<Record<string, unknown>> = []
    const fakeWin = {
      postMessage: (msg: Record<string, unknown>) => posted.push(msg),
    }
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

    const sendFromGuest = (data: unknown) => {
      const evt = new MessageEvent('message', { origin: 'null', data })
      Object.defineProperty(evt, 'source', { value: fakeWin, configurable: true })
      window.dispatchEvent(evt)
    }

    // Ready triggers theme, theme_vars, status, and data messages
    act(() => {
      sendFromGuest({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'ready' })
    })
    expect(posted.some((m) => m.kind === 'theme_vars')).toBe(true)
    expect(posted.some((m) => m.kind === 'status')).toBe(true)
    expect(posted.some((m) => m.kind === 'data')).toBe(true)

    // kind: "height" respects section maxHeight (500 px)
    act(() => {
      sendFromGuest({ channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'height', px: 900 })
    })
    expect(iframe.style.height).toBe('500px')

    // kind: "error" renders readable inline error inside the section
    act(() => {
      sendFromGuest({
        channel: DECK_BRIDGE_CHANNEL,
        nonce,
        kind: 'error',
        message: 'TypeError: cannot read properties of undefined',
        line: 14,
        source: 'error',
      })
    })
    const errEl = el.querySelector('[data-deck-html-error]')
    expect(errEl).not.toBeNull()
    expect(errEl!.textContent).toContain('Line 14')
    expect(errEl!.textContent).toContain('TypeError: cannot read properties of undefined')
  })
})
